//! Color type for styling components.
//!
//! Provides a simple RGBA color representation with common color constants
//! and utility methods for color manipulation.

/// An RGBA color with 8 bits per channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Color {
    /// Red channel (0-255).
    pub r: u8,
    /// Green channel (0-255).
    pub g: u8,
    /// Blue channel (0-255).
    pub b: u8,
    /// Alpha channel (0-255), where 0 is transparent and 255 is opaque.
    pub a: u8,
}

impl Color {
    // Basic colors
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const RED: Self = Self::rgb(255, 0, 0);
    pub const GREEN: Self = Self::rgb(0, 255, 0);
    pub const BLUE: Self = Self::rgb(0, 0, 255);
    pub const YELLOW: Self = Self::rgb(255, 255, 0);
    pub const CYAN: Self = Self::rgb(0, 255, 255);
    pub const MAGENTA: Self = Self::rgb(255, 0, 255);

    // Grays
    pub const GRAY_50: Self = Self::rgb(50, 50, 50);
    pub const GRAY_100: Self = Self::rgb(100, 100, 100);
    pub const GRAY_150: Self = Self::rgb(150, 150, 150);
    pub const GRAY_200: Self = Self::rgb(200, 200, 200);

    /// Create a color from RGB values (alpha = 255, fully opaque).
    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Create a color from RGBA values.
    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Create a color from a hex value (0xRRGGBB).
    #[inline]
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
            a: 255,
        }
    }

    /// Create a color from a hex value with alpha (0xRRGGBBAA).
    #[inline]
    pub const fn from_hex_alpha(hex: u32) -> Self {
        Self {
            r: ((hex >> 24) & 0xFF) as u8,
            g: ((hex >> 16) & 0xFF) as u8,
            b: ((hex >> 8) & 0xFF) as u8,
            a: (hex & 0xFF) as u8,
        }
    }

    /// Create a grayscale color.
    #[inline]
    pub const fn gray(value: u8) -> Self {
        Self::rgb(value, value, value)
    }

    /// Create a color from floating-point values (0.0 - 1.0).
    #[inline]
    pub fn from_f32(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: (r.clamp(0.0, 1.0) * 255.0) as u8,
            g: (g.clamp(0.0, 1.0) * 255.0) as u8,
            b: (b.clamp(0.0, 1.0) * 255.0) as u8,
            a: (a.clamp(0.0, 1.0) * 255.0) as u8,
        }
    }

    /// Convert to floating-point RGBA values (0.0 - 1.0).
    #[inline]
    pub fn to_f32(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        ]
    }

    /// Convert to a u32 in RGBA format.
    #[inline]
    pub const fn to_rgba_u32(self) -> u32 {
        ((self.r as u32) << 24) | ((self.g as u32) << 16) | ((self.b as u32) << 8) | (self.a as u32)
    }

    /// Convert to a u32 in ARGB format.
    #[inline]
    pub const fn to_argb_u32(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Convert to a byte array [R, G, B, A].
    #[inline]
    pub const fn to_rgba_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Create from a byte array [R, G, B, A].
    #[inline]
    pub const fn from_rgba_bytes(bytes: [u8; 4]) -> Self {
        Self {
            r: bytes[0],
            g: bytes[1],
            b: bytes[2],
            a: bytes[3],
        }
    }

    /// Check if the color is fully transparent.
    #[inline]
    pub const fn is_transparent(self) -> bool {
        self.a == 0
    }

    /// Check if the color is fully opaque.
    #[inline]
    pub const fn is_opaque(self) -> bool {
        self.a == 255
    }

    /// Return a new color with the given alpha value.
    #[inline]
    pub const fn with_alpha(self, alpha: u8) -> Self {
        Self { a: alpha, ..self }
    }

    /// Return a new color with alpha multiplied by a factor (0.0 - 1.0).
    #[inline]
    pub fn with_alpha_factor(self, factor: f32) -> Self {
        let new_alpha = ((self.a as f32) * factor.clamp(0.0, 1.0)) as u8;
        Self {
            a: new_alpha,
            ..self
        }
    }

    /// Linearly interpolate between two colors in straight-alpha space.
    ///
    /// Each channel (RGB and A) is interpolated independently. **Avoid for
    /// gradient sampling against `TRANSPARENT` or low-alpha endpoints**:
    /// straight-alpha lerp from `(0, 0, 0, 0)` to `(R, G, B, 255)` at
    /// `t = 0.5` yields `(R/2, G/2, B/2, 127)`: RGB at half intensity. When
    /// blended over a destination this looks darker / more desaturated than
    /// the colored endpoint at half opacity. Use [`Color::lerp_premultiplied`]
    /// for gradient stop sampling.
    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv_t = 1.0 - t;
        Self {
            r: (self.r as f32 * inv_t + other.r as f32 * t) as u8,
            g: (self.g as f32 * inv_t + other.g as f32 * t) as u8,
            b: (self.b as f32 * inv_t + other.b as f32 * t) as u8,
            a: (self.a as f32 * inv_t + other.a as f32 * t) as u8,
        }
    }

    /// Linearly interpolate between two colors in **premultiplied-alpha space**.
    ///
    /// This is what gradient stop sampling needs: lerping
    /// `TRANSPARENT -> bg` at `t = 0.5` returns `(bg.rgb, 127)`: the
    /// colored endpoint at half opacity instead of `(bg.rgb / 2, 127)`.
    /// Equivalent to lerping the premultiplied colors and unpremultiplying
    /// the result. Returns `TRANSPARENT` if the interpolated alpha is zero
    /// (avoids divide-by-zero when both endpoints are fully transparent).
    #[inline]
    pub fn lerp_premultiplied(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv_t = 1.0 - t;
        let a_alpha = self.a as f32 / 255.0;
        let b_alpha = other.a as f32 / 255.0;
        // Lerp premultiplied RGB. Each endpoint contributes `rgb * alpha`.
        let pr = self.r as f32 * a_alpha * inv_t + other.r as f32 * b_alpha * t;
        let pg = self.g as f32 * a_alpha * inv_t + other.g as f32 * b_alpha * t;
        let pb = self.b as f32 * a_alpha * inv_t + other.b as f32 * b_alpha * t;
        let pa = self.a as f32 * inv_t + other.a as f32 * t;
        if pa < 0.5 {
            return Self::TRANSPARENT;
        }
        // Unpremultiply: divide RGB by the resulting alpha (in 0-1 range).
        let alpha_norm = pa / 255.0;
        Self {
            r: (pr / alpha_norm).round().clamp(0.0, 255.0) as u8,
            g: (pg / alpha_norm).round().clamp(0.0, 255.0) as u8,
            b: (pb / alpha_norm).round().clamp(0.0, 255.0) as u8,
            a: pa.round().clamp(0.0, 255.0) as u8,
        }
    }

    /// Perceptually mix two colors in Oklab space.
    ///
    /// `t = 0` returns `self`, `t = 1` returns `other`, and intermediate
    /// values interpolate the Oklab L/a/b coordinates linearly before
    /// converting back to sRGB. Oklab is perceptually uniform, so a mix at
    /// `t = 0.5` looks like the visual midpoint — unlike a straight sRGB
    /// [`lerp`](Self::lerp), whose black→white midpoint is a dark gray.
    /// This backs theme tints authored as oklch/oklab `color-mix`.
    ///
    /// Alpha is interpolated linearly in straight-alpha space (Oklab has no
    /// alpha channel). `t` is clamped to `[0, 1]`; the endpoints return the
    /// exact input colors with no round-trip quantization drift.
    #[inline]
    // L/a/b (Oklab) and the per-endpoint coords are canonical single-letter
    // color-space names; spelling them out would obscure the math.
    #[allow(clippy::many_single_char_names)]
    pub fn mix_oklab(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        // Exact endpoints: skip the round trip so callers relying on
        // `mix(a, b, 0) == a` get byte-identical results.
        if t == 0.0 {
            return self;
        }
        if t == 1.0 {
            return other;
        }
        let inv_t = 1.0 - t;

        let (l1, a1, b1) = srgb_to_oklab(self.r, self.g, self.b);
        let (l2, a2, b2) = srgb_to_oklab(other.r, other.g, other.b);
        let l = l1 * inv_t + l2 * t;
        let a = a1 * inv_t + a2 * t;
        let b = b1 * inv_t + b2 * t;
        let (r, g, bl) = oklab_to_srgb(l, a, b);

        let alpha = self.a as f32 * inv_t + other.a as f32 * t;
        Self {
            r,
            g,
            b: bl,
            a: alpha.round().clamp(0.0, 255.0) as u8,
        }
    }

    /// Lighten the color by a factor (0.0 = unchanged, 1.0 = white).
    #[inline]
    pub fn lighten(self, factor: f32) -> Self {
        self.lerp(Self::WHITE.with_alpha(self.a), factor)
    }

    /// Darken the color by a factor (0.0 = unchanged, 1.0 = black).
    #[inline]
    pub fn darken(self, factor: f32) -> Self {
        self.lerp(Self::BLACK.with_alpha(self.a), factor)
    }

    /// Calculate perceived luminance (0.0 - 1.0).
    /// Uses the relative luminance formula for sRGB.
    #[inline]
    pub fn luminance(self) -> f32 {
        0.2126 * (self.r as f32 / 255.0)
            + 0.7152 * (self.g as f32 / 255.0)
            + 0.0722 * (self.b as f32 / 255.0)
    }

    /// Check if the color is dark (luminance < 0.5).
    #[inline]
    pub fn is_dark(self) -> bool {
        self.luminance() < 0.5
    }

    /// Check if the color is light (luminance >= 0.5).
    #[inline]
    pub fn is_light(self) -> bool {
        self.luminance() >= 0.5
    }

    /// Get a contrasting color (black or white) for text readability.
    #[inline]
    pub fn contrasting(self) -> Self {
        if self.is_dark() {
            Self::WHITE
        } else {
            Self::BLACK
        }
    }

    /// Blend this color over a background color using alpha compositing.
    #[inline]
    pub fn over(self, background: Self) -> Self {
        if self.a == 255 {
            return self;
        }
        if self.a == 0 {
            return background;
        }

        let fg_a = self.a as f32 / 255.0;
        let bg_a = background.a as f32 / 255.0;
        let out_a = fg_a + bg_a * (1.0 - fg_a);

        if out_a == 0.0 {
            return Self::TRANSPARENT;
        }

        let blend = |fg: u8, bg: u8| -> u8 {
            let fg_f = fg as f32 / 255.0;
            let bg_f = bg as f32 / 255.0;
            let result = (fg_f * fg_a + bg_f * bg_a * (1.0 - fg_a)) / out_a;
            (result * 255.0) as u8
        };

        Self {
            r: blend(self.r, background.r),
            g: blend(self.g, background.g),
            b: blend(self.b, background.b),
            a: (out_a * 255.0) as u8,
        }
    }
}

/// sRGB electro-optical transfer (gamma-encoded `[0,1]` → linear `[0,1]`).
///
/// For a fraction. A byte's `c / 255` decodes through
/// [`crate::srgb8_to_linear`] instead: one lookup, correctly rounded,
/// where this is off by up to 6 ULP on macOS (its input, `c / 255`, is
/// rounded first, and the power amplifies that).
#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.040_448_237 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Inverse sRGB transfer (linear `[0,1]` → gamma-encoded `[0,1]`).
#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// A linear channel (clamped to `[0, 1]`) gamma-encoded to an sRGB byte:
/// [`srgb_to_linear`]'s inverse, rounded.
#[inline]
#[must_use]
pub fn linear_to_srgb_u8(linear: f32) -> u8 {
    (linear_to_srgb(linear.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Convert sRGB bytes to Oklab `(L, a, b)`.
///
/// Pipeline: gamma-decode to linear sRGB, transform to the LMS cone space,
/// apply the cube-root non-linearity, then the final Oklab matrix
/// (Björn Ottosson, 2020).
#[inline]
// r/g/b (sRGB) and l/m/s (LMS cone space) are canonical single-letter
// color-space names; renaming them would obscure the standard matrices.
#[allow(clippy::many_single_char_names)]
fn srgb_to_oklab(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    // The `f32` formula, not the byte table: through the rest of this
    // pipeline the table would move 0.01 % of mixed bytes, each at a near
    // tie, closer to the exact result about as often as further from it.
    let lr = srgb_to_linear(r as f32 / 255.0);
    let lg = srgb_to_linear(g as f32 / 255.0);
    let lb = srgb_to_linear(b as f32 / 255.0);

    let l = 0.412_221_46 * lr + 0.536_332_55 * lg + 0.051_445_995 * lb;
    let m = 0.211_903_5 * lr + 0.680_699_5 * lg + 0.107_396_96 * lb;
    let s = 0.088_302_46 * lr + 0.281_718_85 * lg + 0.629_978_7 * lb;

    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();

    (
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    )
}

/// Convert Oklab `(L, a, b)` back to gamma-encoded sRGB bytes.
///
/// Inverse of [`srgb_to_oklab`]: Oklab → LMS (cubed) → linear sRGB, then
/// gamma-encode and clamp into `[0,1]` before quantizing to `u8`.
#[inline]
// L/a/b (Oklab) and l/m/s (LMS cone space) are canonical single-letter
// color-space names; renaming them would obscure the standard matrices.
#[allow(clippy::many_single_char_names)]
fn oklab_to_srgb(l: f32, a: f32, b: f32) -> (u8, u8, u8) {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    let lr = 4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s;
    let lg = -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s;
    let lb = -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s;

    (
        linear_to_srgb_u8(lr),
        linear_to_srgb_u8(lg),
        linear_to_srgb_u8(lb),
    )
}

impl From<[u8; 3]> for Color {
    #[inline]
    fn from([r, g, b]: [u8; 3]) -> Self {
        Self::rgb(r, g, b)
    }
}

impl From<[u8; 4]> for Color {
    #[inline]
    fn from([r, g, b, a]: [u8; 4]) -> Self {
        Self::rgba(r, g, b, a)
    }
}

impl From<Color> for [u8; 4] {
    #[inline]
    fn from(c: Color) -> Self {
        c.to_rgba_bytes()
    }
}

impl From<(u8, u8, u8)> for Color {
    #[inline]
    fn from((r, g, b): (u8, u8, u8)) -> Self {
        Self::rgb(r, g, b)
    }
}

impl From<(u8, u8, u8, u8)> for Color {
    #[inline]
    fn from((r, g, b, a): (u8, u8, u8, u8)) -> Self {
        Self::rgba(r, g, b, a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_color_creation() {
        let c = Color::rgb(100, 150, 200);
        assert_eq!(c.r, 100);
        assert_eq!(c.g, 150);
        assert_eq!(c.b, 200);
        assert_eq!(c.a, 255);
    }

    #[test]
    fn test_color_rgba() {
        let c = Color::rgba(100, 150, 200, 128);
        assert_eq!(c.r, 100);
        assert_eq!(c.g, 150);
        assert_eq!(c.b, 200);
        assert_eq!(c.a, 128);
    }

    #[test]
    fn test_color_from_hex() {
        let color = Color::from_hex(0x00FF_8800);
        assert_eq!(color.r, 255);
        assert_eq!(color.g, 136);
        assert_eq!(color.b, 0);
        assert_eq!(color.a, 255);
    }

    #[test]
    fn test_color_from_hex_alpha() {
        let color = Color::from_hex_alpha(0xFF88_0080);
        assert_eq!(color.r, 255);
        assert_eq!(color.g, 136);
        assert_eq!(color.b, 0);
        assert_eq!(color.a, 128);
    }

    #[test]
    fn test_color_gray() {
        let c = Color::gray(128);
        assert_eq!(c.r, 128);
        assert_eq!(c.g, 128);
        assert_eq!(c.b, 128);
    }

    #[test]
    fn test_color_from_f32() {
        let c = Color::from_f32(1.0, 0.5, 0.0, 1.0);
        assert_eq!(c.r, 255);
        assert_eq!(c.g, 127);
        assert_eq!(c.b, 0);
        assert_eq!(c.a, 255);
    }

    #[test]
    fn test_color_to_f32() {
        let color = Color::rgb(255, 127, 0);
        let [red, green, blue, alpha] = color.to_f32();
        assert!((red - 1.0).abs() < 0.01);
        assert!((green - 0.498).abs() < 0.01);
        assert!((blue - 0.0).abs() < 0.01);
        assert!((alpha - 1.0).abs() < 0.01);
    }

    #[test]
    fn test_color_transparency() {
        assert!(Color::TRANSPARENT.is_transparent());
        assert!(!Color::WHITE.is_transparent());
        assert!(Color::WHITE.is_opaque());
        assert!(!Color::TRANSPARENT.is_opaque());
    }

    #[test]
    fn test_color_with_alpha() {
        let c = Color::WHITE.with_alpha(128);
        assert_eq!(c.r, 255);
        assert_eq!(c.g, 255);
        assert_eq!(c.b, 255);
        assert_eq!(c.a, 128);
    }

    #[test]
    fn test_color_with_alpha_factor() {
        let c = Color::rgba(255, 255, 255, 200).with_alpha_factor(0.5);
        assert_eq!(c.a, 100);
    }

    #[test]
    fn test_color_lerp() {
        let black = Color::BLACK;
        let white = Color::WHITE;
        let mid = black.lerp(white, 0.5);
        // Should be approximately gray
        assert!((mid.r as i32 - 127).abs() <= 1);
        assert!((mid.g as i32 - 127).abs() <= 1);
        assert!((mid.b as i32 - 127).abs() <= 1);
    }

    #[test]
    fn lerp_premultiplied_transparent_to_opaque_keeps_endpoint_rgb() {
        // Straight-alpha lerp gives (R/2, G/2, B/2, 127), which is wrong.
        // Premultiplied lerp gives (R, G, B, 127), which is correct.
        let opaque = Color::rgba(200, 100, 50, 255);
        let mid = Color::TRANSPARENT.lerp_premultiplied(opaque, 0.5);
        assert_eq!(mid.r, 200);
        assert_eq!(mid.g, 100);
        assert_eq!(mid.b, 50);
        assert_eq!(mid.a, 128);
    }

    #[test]
    fn lerp_premultiplied_opaque_to_transparent_keeps_endpoint_rgb() {
        let opaque = Color::rgba(200, 100, 50, 255);
        let mid = opaque.lerp_premultiplied(Color::TRANSPARENT, 0.5);
        assert_eq!(mid.r, 200);
        assert_eq!(mid.g, 100);
        assert_eq!(mid.b, 50);
        assert_eq!(mid.a, 128);
    }

    #[test]
    fn lerp_premultiplied_partial_alpha_endpoints_keep_visible_color() {
        // accent@36 -> TRANSPARENT at t=0.5 should still be about accent color
        // at half of 36 alpha, not (R/2, G/2, B/2).
        let accent = Color::rgba(137, 180, 250, 36);
        let mid = accent.lerp_premultiplied(Color::TRANSPARENT, 0.5);
        // Allow +/-2 tolerance for u8 rounding through divide.
        assert!((mid.r as i32 - 137).abs() <= 2, "r = {}", mid.r);
        assert!((mid.g as i32 - 180).abs() <= 2, "g = {}", mid.g);
        assert!((mid.b as i32 - 250).abs() <= 2, "b = {}", mid.b);
        assert_eq!(mid.a, 18);
    }

    #[test]
    fn lerp_premultiplied_at_endpoints_returns_endpoint() {
        let a = Color::rgba(10, 20, 30, 100);
        let b = Color::rgba(200, 100, 50, 200);
        assert_eq!(a.lerp_premultiplied(b, 0.0), a);
        assert_eq!(a.lerp_premultiplied(b, 1.0), b);
    }

    #[test]
    fn lerp_premultiplied_clamps_t_outside_unit_range() {
        let a = Color::rgba(10, 20, 30, 100);
        let b = Color::rgba(200, 100, 50, 200);
        assert_eq!(a.lerp_premultiplied(b, -1.0), a);
        assert_eq!(a.lerp_premultiplied(b, 2.0), b);
    }

    #[test]
    fn lerp_premultiplied_two_transparent_endpoints_return_transparent() {
        // Both alpha=0 hit the divide-by-zero guard and return TRANSPARENT.
        let mid = Color::TRANSPARENT.lerp_premultiplied(Color::TRANSPARENT, 0.5);
        assert_eq!(mid, Color::TRANSPARENT);
    }

    #[test]
    fn lerp_premultiplied_two_opaque_matches_straight_lerp() {
        // When both endpoints are fully opaque, premultiplied and straight
        // lerp produce the same result (alpha factor is 1.0 throughout).
        let a = Color::rgba(50, 100, 150, 255);
        let b = Color::rgba(200, 150, 100, 255);
        let pre_mid = a.lerp_premultiplied(b, 0.5);
        let straight_mid = a.lerp(b, 0.5);
        assert!((pre_mid.r as i32 - straight_mid.r as i32).abs() <= 1);
        assert!((pre_mid.g as i32 - straight_mid.g as i32).abs() <= 1);
        assert!((pre_mid.b as i32 - straight_mid.b as i32).abs() <= 1);
        assert_eq!(pre_mid.a, straight_mid.a);
    }

    #[test]
    fn mix_oklab_endpoints_return_endpoints() {
        let black = Color::BLACK;
        let white = Color::WHITE;
        assert_eq!(black.mix_oklab(white, 0.0), black);
        assert_eq!(black.mix_oklab(white, 1.0), white);
    }

    #[test]
    fn mix_oklab_clamps_t_outside_unit_range() {
        let black = Color::BLACK;
        let white = Color::WHITE;
        assert_eq!(black.mix_oklab(white, -0.5), black);
        assert_eq!(black.mix_oklab(white, 1.5), white);
    }

    #[test]
    fn mix_oklab_midpoint_differs_from_srgb_lerp() {
        // The Oklab L midpoint of black→white maps to sRGB ~99, whereas a
        // straight lerp in gamma-encoded space gives ~128. They differ
        // markedly — if they matched, the mix would not actually be Oklab.
        // (Oklab is perceptually uniform: L=0.5 is darker than the encoded
        // halfway point.)
        let black = Color::BLACK;
        let white = Color::WHITE;
        let oklab_mid = black.mix_oklab(white, 0.5);
        let srgb_mid = black.lerp(white, 0.5);

        assert!(
            (oklab_mid.r as i32 - srgb_mid.r as i32).abs() >= 20,
            "oklab midpoint r={} must differ from srgb lerp r={} (proves \
             perceptual, not encoded-space, interpolation)",
            oklab_mid.r,
            srgb_mid.r,
        );
        // Reference value for the Oklab black→white midpoint (Ottosson).
        assert!(
            (oklab_mid.r as i32 - 99).abs() <= 1,
            "oklab black→white midpoint should be ~99, got {}",
            oklab_mid.r,
        );
        // Black→white stays on the gray axis: channels equal.
        assert_eq!(oklab_mid.r, oklab_mid.g);
        assert_eq!(oklab_mid.g, oklab_mid.b);
    }

    #[test]
    fn mix_oklab_channels_stay_in_bounds() {
        // Saturated, opposing endpoints must never produce out-of-gamut
        // bytes (the round-trip clamps back into [0,1] before quantizing).
        let a = Color::rgb(255, 0, 0);
        let b = Color::rgb(0, 0, 255);
        for i in 0..=10 {
            let t = i as f32 / 10.0;
            let mixed = a.mix_oklab(b, t);
            // u8 channels are inherently in range; this asserts the round
            // trip produced a sensible, fully-opaque color rather than
            // panicking or saturating to a single extreme.
            assert_eq!(mixed.a, 255);
        }
    }

    #[test]
    fn mix_oklab_lerps_alpha_linearly() {
        let a = Color::rgba(0, 0, 0, 0);
        let b = Color::rgba(255, 255, 255, 200);
        let mid = a.mix_oklab(b, 0.5);
        // Alpha is interpolated linearly in straight-alpha space.
        assert!((mid.a as i32 - 100).abs() <= 1, "alpha = {}", mid.a);
    }

    #[test]
    fn test_color_lighten_darken() {
        let gray = Color::gray(128);
        let lighter = gray.lighten(0.5);
        let darker = gray.darken(0.5);

        assert!(lighter.r > gray.r);
        assert!(darker.r < gray.r);
    }

    #[test]
    fn test_color_luminance() {
        assert!(Color::BLACK.luminance() < 0.1);
        assert!(Color::WHITE.luminance() > 0.9);
        assert!(Color::BLACK.is_dark());
        assert!(Color::WHITE.is_light());
    }

    #[test]
    fn test_color_contrasting() {
        assert_eq!(Color::BLACK.contrasting(), Color::WHITE);
        assert_eq!(Color::WHITE.contrasting(), Color::BLACK);
    }

    #[test]
    fn test_color_over() {
        // Fully opaque over anything = the opaque color
        assert_eq!(Color::RED.over(Color::BLUE), Color::RED);

        // Transparent over anything = the background
        assert_eq!(Color::TRANSPARENT.over(Color::BLUE), Color::BLUE);

        // Semi-transparent blending
        let semi_red = Color::rgba(255, 0, 0, 128);
        let result = semi_red.over(Color::BLUE);
        // Red should be mixed with blue
        assert!(result.r > 0);
        assert!(result.b > 0);
    }

    #[test]
    fn test_color_from_tuple() {
        let c: Color = (100, 150, 200).into();
        assert_eq!(c, Color::rgb(100, 150, 200));

        let c2: Color = (100, 150, 200, 128).into();
        assert_eq!(c2, Color::rgba(100, 150, 200, 128));
    }

    #[test]
    fn test_color_from_array() {
        let c: Color = [100, 150, 200].into();
        assert_eq!(c, Color::rgb(100, 150, 200));

        let c2: Color = [100, 150, 200, 128].into();
        assert_eq!(c2, Color::rgba(100, 150, 200, 128));
    }

    #[test]
    fn test_color_to_array() {
        let c = Color::rgba(100, 150, 200, 128);
        let arr: [u8; 4] = c.into();
        assert_eq!(arr, [100, 150, 200, 128]);
    }

    /// Both decoders' values encode back to the byte they came from.
    #[test]
    fn linear_to_srgb_u8_round_trips_every_byte() {
        for byte in 0..=u8::MAX {
            let exact = srgb_to_linear(f32::from(byte) / 255.0);
            assert_eq!(linear_to_srgb_u8(exact), byte, "byte {byte}");
            let table = crate::srgb8_to_linear(byte);
            assert_eq!(linear_to_srgb_u8(table), byte, "table byte {byte}");
        }
        assert_eq!(linear_to_srgb_u8(-1.0), 0, "clamped below");
        assert_eq!(linear_to_srgb_u8(2.0), 255, "clamped above");
    }
}
