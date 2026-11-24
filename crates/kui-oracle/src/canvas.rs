//! The renderer's texel storage and blend equation, on the CPU.
//!
//! The retained target is an sRGB8 texture: a texel holds the sRGB encoding
//! of linear, premultiplied red, green and blue, and a linear alpha. A draw
//! decodes the texel, blends premultiplied in linear light
//! (`PREMULTIPLIED_ALPHA_BLENDING`) and encodes the result again.

use std::sync::OnceLock;

use image::RgbaImage;
use kui_records::{Paint, PaletteEntry};

/// A rectangle of whole device pixels: columns `left..right`, rows
/// `top..bottom`. Empty when either range is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    /// The first column.
    pub left: i32,
    /// The first row.
    pub top: i32,
    /// One past the last column.
    pub right: i32,
    /// One past the last row.
    pub bottom: i32,
}

impl PixelRect {
    /// Columns `left..right` and rows `top..bottom`.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The whole frame of a `width` × `height` target.
    pub const fn frame(width: u32, height: u32) -> Self {
        Self::new(0, 0, width as i32, height as i32)
    }

    /// Every pixel `bounds` (left, top, right, bottom in device pixels)
    /// touches.
    pub fn touched_by(bounds: [f32; 4]) -> Self {
        let clamp = |v: f32| v.clamp(-1.0e6, 1.0e6);
        Self::new(
            clamp(bounds[0].floor()) as i32,
            clamp(bounds[1].floor()) as i32,
            clamp(bounds[2].ceil()) as i32,
            clamp(bounds[3].ceil()) as i32,
        )
    }

    /// The pixels in both.
    pub fn intersect(self, other: Self) -> Self {
        Self::new(
            self.left.max(other.left),
            self.top.max(other.top),
            self.right.min(other.right),
            self.bottom.min(other.bottom),
        )
    }

    /// Whether it holds no pixel.
    pub const fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    /// Whether pixel `(x, y)` is in it.
    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// Grown by `by` pixels on every side.
    pub const fn outset(self, by: i32) -> Self {
        Self::new(
            self.left - by,
            self.top - by,
            self.right + by,
            self.bottom + by,
        )
    }

    /// Columns.
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    /// Rows.
    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

/// How much of each pixel of an area a shape covers, 0 to 1.
#[derive(Clone, Debug)]
pub struct Coverage {
    area: PixelRect,
    values: Vec<f32>,
}

impl Coverage {
    /// No pixel covered.
    pub fn empty() -> Self {
        Self::zeroed(PixelRect::new(0, 0, 0, 0))
    }

    /// `area` with no pixel covered yet.
    pub fn zeroed(area: PixelRect) -> Self {
        let area = if area.is_empty() {
            PixelRect::new(0, 0, 0, 0)
        } else {
            area
        };
        Self {
            area,
            values: vec![0.0; (area.width() * area.height()) as usize],
        }
    }

    /// The pixels it holds a value for.
    pub const fn area(&self) -> PixelRect {
        self.area
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        self.area
            .contains(x, y)
            .then(|| ((y - self.area.top) * self.area.width() + (x - self.area.left)) as usize)
    }

    /// The coverage of pixel `(x, y)`; 0 outside the area.
    pub fn at(&self, x: i32, y: i32) -> f32 {
        self.index(x, y).map_or(0.0, |index| self.values[index])
    }

    /// Set the coverage of pixel `(x, y)`, inside the area.
    pub fn set(&mut self, x: i32, y: i32, value: f32) {
        if let Some(index) = self.index(x, y) {
            self.values[index] = value;
        }
    }

    /// Each pixel's coverage times its share inside `clip` ([`clip_share`]).
    pub fn clip(&mut self, clip: [f32; 4]) {
        let area = self.area;
        let mut values = self.values.iter_mut();
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                if let Some(value) = values.next() {
                    *value *= clip_share(x, y, clip);
                }
            }
        }
    }
}

/// The share of pixel `(x, y)` inside `clip`, a device box x0, y0, x1, y1.
///
/// It is the area of the pixel's unit square inside the box, so 1 for a
/// pixel wholly inside and 0 for one wholly outside, worked out in f64 from
/// the box alone, with nothing of the shaders' edge functions.
pub fn clip_share(x: i32, y: i32, clip: [f32; 4]) -> f32 {
    let span = |lo: f32, hi: f32, at: i32| {
        let (left, right) = (f64::from(at), f64::from(at) + 1.0);
        (f64::from(hi).min(right) - f64::from(lo).max(left)).max(0.0)
    };
    (span(clip[0], clip[2], x) * span(clip[1], clip[3], y)) as f32
}

/// Texels over a [`PixelRect`], stored as the retained target stores them.
#[derive(Clone, Debug)]
pub struct Canvas {
    area: PixelRect,
    texels: Vec<[u8; 4]>,
}

impl Canvas {
    /// A transparent canvas over `area`.
    pub fn new(area: PixelRect) -> Self {
        let len = (area.width() * area.height()) as usize;
        Self {
            area,
            texels: vec![[0; 4]; len],
        }
    }

    /// The pixels it holds.
    pub const fn area(&self) -> PixelRect {
        self.area
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        self.area
            .contains(x, y)
            .then(|| ((y - self.area.top) * self.area.width() + (x - self.area.left)) as usize)
    }

    /// The texel at `(x, y)` decoded: linear premultiplied colour and
    /// alpha. Transparent outside the canvas.
    pub fn linear(&self, x: i32, y: i32) -> [f32; 4] {
        self.index(x, y).map_or([0.0; 4], |index| {
            let [red, green, blue, alpha] = self.texels[index];
            [
                decode(red),
                decode(green),
                decode(blue),
                f32::from(alpha) / 255.0,
            ]
        })
    }

    /// Store a linear premultiplied value at `(x, y)`, as an sRGB target
    /// does. Nothing outside the canvas.
    pub fn store(&mut self, x: i32, y: i32, value: [f32; 4]) {
        if let Some(index) = self.index(x, y) {
            let [red, green, blue, alpha] = value;
            self.texels[index] = [encode(red), encode(green), encode(blue), unorm(alpha)];
        }
    }

    /// Premultiplied blending: the source plus what is there times one
    /// minus the source's alpha.
    pub fn blend_premultiplied(&mut self, x: i32, y: i32, source: [f32; 4]) {
        let keep = 1.0 - source[3].clamp(0.0, 1.0);
        let there = self.linear(x, y);
        let mut blended = [0.0; 4];
        for ((out, from), under) in blended.iter_mut().zip(source).zip(there) {
            *out = from + under * keep;
        }
        self.store(x, y, blended);
    }

    /// Blend `color` (linear premultiplied) times each pixel's coverage.
    pub fn paint(&mut self, coverage: &Coverage, color: [f32; 4]) {
        let area = coverage.area().intersect(self.area);
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let cover = coverage.at(x, y);
                if cover > 0.0 {
                    self.blend_premultiplied(x, y, color.map(|c| c * cover));
                }
            }
        }
    }

    /// The canvas as an image whose `(0, 0)` is the area's first pixel.
    pub fn to_image(&self) -> RgbaImage {
        RgbaImage::from_raw(
            self.area.width() as u32,
            self.area.height() as u32,
            self.texels.concat(),
        )
        .expect("a canvas holds width x height texels")
    }
}

/// An sRGB-encoded byte decoded to linear, as a texture read does.
pub fn decode(byte: u8) -> f32 {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|value| kui_types::srgb_to_linear(value as f32 / 255.0))
    })[usize::from(byte)]
}

/// A linear value encoded to an sRGB byte, as an sRGB target stores it.
pub fn encode(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    unorm(encoded)
}

/// A value in 0..=1 stored as a unorm byte.
pub fn unorm(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A colour word as the renderer reads it: linear premultiplied RGBA. A
/// palette slot past `palette` is transparent.
pub fn paint_linear(paint: Option<Paint>, palette: &[PaletteEntry]) -> [f32; 4] {
    match paint {
        Some(Paint::Literal(color)) => {
            let alpha = f32::from(color.a) / 255.0;
            let channel = |c: u8| kui_types::srgb_to_linear(f32::from(c) / 255.0) * alpha;
            [channel(color.r), channel(color.g), channel(color.b), alpha]
        }
        Some(Paint::Palette { slot, alpha }) => {
            let entry = palette.get(usize::from(slot)).copied().unwrap_or_default();
            entry.rgba.map(|c| c * f32::from(alpha) / 255.0)
        }
        None => [0.0; 4],
    }
}

#[cfg(test)]
mod tests {
    use kui_types::Color;

    use super::*;

    #[test]
    fn every_byte_survives_a_decode_and_an_encode() {
        for byte in 0..=u8::MAX {
            assert_eq!(encode(decode(byte)), byte, "byte {byte}");
        }
        assert_eq!(unorm(0.5), 128);
        assert_eq!(encode(0.5), 188);
    }

    #[test]
    fn a_premultiplied_blend_adds_the_source_to_what_it_leaves() {
        let mut canvas = Canvas::new(PixelRect::frame(1, 1));
        canvas.blend_premultiplied(0, 0, [0.25, 0.0, 0.0, 0.5]);
        assert_eq!(canvas.to_image().get_pixel(0, 0).0, [137, 0, 0, 128]);
        canvas.blend_premultiplied(0, 0, [0.0, 0.0, 0.25, 0.25]);
        assert_eq!(canvas.to_image().get_pixel(0, 0).0, [120, 0, 137, 160]);
    }

    #[test]
    fn paint_scales_the_colour_by_coverage_and_skips_uncovered_pixels() {
        let mut coverage = Coverage::zeroed(PixelRect::new(0, 0, 2, 1));
        coverage.set(0, 0, 0.5);
        coverage.set(5, 5, 1.0); // outside: ignored
        let mut canvas = Canvas::new(PixelRect::frame(3, 1));
        canvas.paint(&coverage, [1.0, 1.0, 1.0, 1.0]);
        let image = canvas.to_image();
        assert_eq!(image.get_pixel(0, 0).0, [188, 188, 188, 128]);
        assert_eq!(image.get_pixel(1, 0).0, [0; 4]);
        assert_eq!(coverage.at(9, 9), 0.0);
    }

    #[test]
    fn colour_words_decode_like_the_shader() {
        let palette = [PaletteEntry::from_color(Color::rgb(255, 0, 0))];
        assert_eq!(
            paint_linear(Some(Paint::Palette { slot: 0, alpha: 51 }), &palette),
            [0.2, 0.0, 0.0, 0.2]
        );
        assert_eq!(paint_linear(Some(Paint::slot(7)), &palette), [0.0; 4]);
        let lit = paint_linear(Some(Paint::Literal(Color::rgba(255, 0, 188, 128))), &[]);
        assert!((lit[2] - 0.5 * 128.0 / 255.0).abs() < 0.003, "{lit:?}");
        assert_eq!(lit[3], 128.0 / 255.0);
    }

    #[test]
    fn pixel_rects_touch_intersect_and_outset() {
        assert_eq!(
            PixelRect::touched_by([0.5, 1.0, 2.5, 3.4]),
            PixelRect::new(0, 1, 3, 4)
        );
        assert!(PixelRect::new(0, 0, 4, 0).is_empty());
        assert_eq!(
            PixelRect::new(1, 1, 2, 2).outset(1),
            PixelRect::new(0, 0, 3, 3)
        );
        assert_eq!(
            PixelRect::new(0, 0, 4, 4).intersect(PixelRect::new(2, -1, 9, 3)),
            PixelRect::new(2, 0, 4, 3)
        );
    }
}
