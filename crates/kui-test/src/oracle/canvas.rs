//! kui's texel storage and blend equations, on the CPU.
//!
//! Every kui target and scratch texture is `Rgba8UnormSrgb`. A texel holds
//! the sRGB encoding of linear, premultiplied red, green and blue, and a
//! linear alpha. A draw decodes the texel, blends in linear light and
//! encodes the result again. Geometry blends straight alpha
//! (`ALPHA_BLENDING`); group, blur, backdrop and static-graphic composites
//! blend premultiplied.

use std::sync::OnceLock;

use image::RgbaImage;
use kui::style::Color;

/// A rectangle of whole physical pixels: columns `left..right`, rows
/// `top..bottom`. Empty when either range is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelRect {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
}

impl PixelRect {
    pub(super) const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The whole frame of a `width` x `height` target.
    pub(super) const fn frame(width: u32, height: u32) -> Self {
        Self::new(0, 0, width as i32, height as i32)
    }

    /// The pixels whose centres lie in `bounds` (left, top, right, bottom,
    /// in physical pixels), as the GPU rasterises a quad: a centre on the
    /// left or top edge is in, one on the right or bottom edge is out.
    pub(super) fn covered_by(bounds: [f32; 4]) -> Self {
        let first = |edge: f32| (edge - 0.5).ceil() as i32;
        Self::new(
            first(bounds[0]),
            first(bounds[1]),
            first(bounds[2]),
            first(bounds[3]),
        )
    }

    /// Every pixel `bounds` touches: the scissor kui derives from a clip.
    pub(super) fn touched_by(bounds: [f32; 4]) -> Self {
        Self::new(
            bounds[0].floor() as i32,
            bounds[1].floor() as i32,
            bounds[2].ceil() as i32,
            bounds[3].ceil() as i32,
        )
    }

    pub(super) fn intersect(self, other: Self) -> Self {
        Self::new(
            self.left.max(other.left),
            self.top.max(other.top),
            self.right.min(other.right),
            self.bottom.min(other.bottom),
        )
    }

    pub(super) const fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    pub(super) const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub(super) const fn outset(self, by: i32) -> Self {
        Self::new(
            self.left - by,
            self.top - by,
            self.right + by,
            self.bottom + by,
        )
    }

    pub(super) fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub(super) fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

/// Texels over a [`PixelRect`], stored as kui's targets store them.
#[derive(Clone)]
pub(super) struct Canvas {
    area: PixelRect,
    texels: Vec<[u8; 4]>,
}

impl Canvas {
    /// A transparent canvas over `area`.
    pub(super) fn new(area: PixelRect) -> Self {
        let len = (area.width() * area.height()) as usize;
        Self {
            area,
            texels: vec![[0; 4]; len],
        }
    }

    pub(super) const fn area(&self) -> PixelRect {
        self.area
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        self.area
            .contains(x, y)
            .then(|| ((y - self.area.top) * self.area.width() + (x - self.area.left)) as usize)
    }

    /// The texel at `(x, y)` decoded: linear premultiplied colour and
    /// alpha. Transparent outside the canvas.
    pub(super) fn linear(&self, x: i32, y: i32) -> [f32; 4] {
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
    pub(super) fn store(&mut self, x: i32, y: i32, value: [f32; 4]) {
        if let Some(index) = self.index(x, y) {
            let [red, green, blue, alpha] = value;
            self.texels[index] = [encode(red), encode(green), encode(blue), unorm(alpha)];
        }
    }

    /// `ALPHA_BLENDING` of a straight-alpha linear colour: colour times
    /// alpha plus what is there times one minus alpha; alpha plus what is
    /// there times one minus alpha.
    pub(super) fn blend_straight(&mut self, x: i32, y: i32, rgb: [f32; 3], alpha: f32) {
        let alpha = alpha.clamp(0.0, 1.0);
        let keep = 1.0 - alpha;
        let [red, green, blue, there] = self.linear(x, y);
        self.store(
            x,
            y,
            [
                rgb[0] * alpha + red * keep,
                rgb[1] * alpha + green * keep,
                rgb[2] * alpha + blue * keep,
                alpha + there * keep,
            ],
        );
    }

    /// Premultiplied blending: the source plus what is there times one
    /// minus the source's alpha.
    pub(super) fn blend_premultiplied(&mut self, x: i32, y: i32, source: [f32; 4]) {
        let keep = 1.0 - source[3].clamp(0.0, 1.0);
        let there = self.linear(x, y);
        let mut blended = [0.0; 4];
        for ((out, from), under) in blended.iter_mut().zip(source).zip(there) {
            *out = from + under * keep;
        }
        self.store(x, y, blended);
    }

    /// Composite `layer` over this canvas where both lie, within `within`.
    pub(super) fn composite(&mut self, layer: &Self, within: PixelRect) {
        let area = layer.area.intersect(within).intersect(self.area);
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let Some(index) = layer.index(x, y) else {
                    continue;
                };
                if layer.texels[index] != [0; 4] {
                    self.blend_premultiplied(x, y, layer.linear(x, y));
                }
            }
        }
    }

    /// Multiply every texel by `mask`'s alpha at the same pixel: a mask
    /// group's content times its mask.
    pub(super) fn multiply_by_alpha_of(&mut self, mask: &Self) {
        let area = self.area;
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let coverage = mask.linear(x, y)[3];
                let kept = self.linear(x, y).map(|channel| channel * coverage);
                self.store(x, y, kept);
            }
        }
    }

    /// The canvas as an image whose `(0, 0)` is the area's first pixel.
    pub(super) fn to_image(&self) -> RgbaImage {
        RgbaImage::from_raw(
            self.area.width() as u32,
            self.area.height() as u32,
            self.texels.concat(),
        )
        .expect("a canvas holds width x height texels")
    }
}

/// An sRGB-encoded byte decoded to linear, as a texture sample does.
pub(super) fn decode(byte: u8) -> f32 {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|value| srgb_to_linear(value as f32 / 255.0)))
        [usize::from(byte)]
}

/// kui's `color_to_linear` for one channel: the piecewise sRGB curve.
pub(super) fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// A linear value encoded to an sRGB byte, as an sRGB target stores it.
pub(super) fn encode(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    unorm(encoded)
}

/// A value in 0..=1 stored as a unorm byte.
pub(super) fn unorm(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A colour as kui's vertex colour: linear red, green and blue, and alpha.
pub(super) fn linear_color(color: Color) -> ([f32; 3], f32) {
    let channel = |value: u8| srgb_to_linear(f32::from(value) / 255.0);
    (
        [channel(color.r), channel(color.g), channel(color.b)],
        f32::from(color.a) / 255.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_survives_a_decode_and_an_encode() {
        for byte in 0..=u8::MAX {
            assert_eq!(encode(decode(byte)), byte, "byte {byte}");
        }
        assert_eq!(unorm(0.5), 128);
        assert_eq!(encode(0.5), 188);
        assert_eq!(encode(0.25), 137);
    }

    #[test]
    fn a_straight_blend_mixes_in_linear_light() {
        let mut canvas = Canvas::new(PixelRect::frame(1, 1));
        canvas.store(0, 0, [1.0; 4]);
        canvas.blend_straight(0, 0, [1.0, 0.0, 0.0], 0.5);
        assert_eq!(canvas.to_image().get_pixel(0, 0).0, [255, 188, 188, 255]);
        // What is there is decoded first: the stored 188s are 0.5 in linear
        // light, not 188 / 255.
        canvas.blend_straight(0, 0, [0.0, 0.0, 1.0], 0.5);
        assert_eq!(canvas.to_image().get_pixel(0, 0).0, [188, 137, 225, 255]);
    }

    #[test]
    fn a_premultiplied_blend_adds_the_source_to_what_it_leaves() {
        let mut canvas = Canvas::new(PixelRect::frame(1, 1));
        canvas.blend_premultiplied(0, 0, [0.25, 0.0, 0.0, 0.5]);
        assert_eq!(canvas.to_image().get_pixel(0, 0).0, [137, 0, 0, 128]);
        // What it leaves is the decoded texel times one minus 0.25.
        canvas.blend_premultiplied(0, 0, [0.0, 0.0, 0.25, 0.25]);
        assert_eq!(canvas.to_image().get_pixel(0, 0).0, [120, 0, 137, 160]);
    }

    #[test]
    fn a_composite_puts_a_layer_where_it_lies_and_within_the_clip_only() {
        let mut layer = Canvas::new(PixelRect::new(2, 1, 4, 3));
        for (x, y) in [(2, 1), (3, 1), (2, 2), (3, 2)] {
            layer.store(x, y, [0.0, 0.0, 1.0, 1.0]);
        }
        let mut canvas = Canvas::new(PixelRect::frame(5, 4));
        assert_eq!(canvas.area(), PixelRect::new(0, 0, 5, 4));
        canvas.composite(&layer, PixelRect::new(0, 0, 3, 4));
        let image = canvas.to_image();
        assert_eq!(image.get_pixel(2, 1).0, [0, 0, 255, 255]);
        assert_eq!(image.get_pixel(3, 1).0, [0; 4], "outside the clip");
        assert_eq!(image.get_pixel(1, 1).0, [0; 4], "outside the layer");
    }

    #[test]
    fn a_mask_keeps_what_lies_under_its_alpha() {
        let mut content = Canvas::new(PixelRect::frame(3, 1));
        for x in 0..3 {
            content.store(x, 0, [1.0; 4]);
        }
        let mut mask = Canvas::new(PixelRect::frame(3, 1));
        mask.store(0, 0, [1.0; 4]);
        // Black at half alpha: the mask's alpha counts, not its colour.
        mask.store(2, 0, [0.0, 0.0, 0.0, 0.5]);
        content.multiply_by_alpha_of(&mask);
        let image = content.to_image();
        assert_eq!(image.get_pixel(0, 0).0, [255; 4]);
        assert_eq!(image.get_pixel(1, 0).0, [0; 4]);
        assert_eq!(image.get_pixel(2, 0).0, [188, 188, 188, 128]);
    }

    #[test]
    fn a_quad_covers_the_pixels_whose_centres_it_holds_and_a_clip_every_pixel_it_touches() {
        assert_eq!(
            PixelRect::covered_by([0.5, 1.0, 2.5, 3.4]),
            PixelRect::new(0, 1, 2, 3)
        );
        assert_eq!(
            PixelRect::covered_by([0.6, 0.4, 2.6, 2.5]),
            PixelRect::new(1, 0, 3, 2)
        );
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

    #[test]
    fn a_colour_is_decoded_to_linear_with_its_alpha_unchanged() {
        let (rgb, alpha) = linear_color(Color::rgba(255, 0, 188, 128));
        assert_eq!(rgb[0], 1.0);
        assert_eq!(rgb[1], 0.0);
        assert!((rgb[2] - 0.5).abs() < 0.005, "{}", rgb[2]);
        assert!((alpha - 128.0 / 255.0).abs() < f32::EPSILON);
    }
}
