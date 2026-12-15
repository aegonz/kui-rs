//! The renderer's texel storage and blend equation, on the CPU.
//!
//! The retained target is an sRGB8 texture: a texel holds the sRGB encoding
//! of linear, premultiplied red, green and blue, and a linear alpha. A draw
//! decodes the texel, blends premultiplied in linear light
//! (`PREMULTIPLIED_ALPHA_BLENDING`) and encodes the result again.
//!
//! A shape's outline becomes each pixel's coverage through tiny-skia
//! ([`fill_path`]), sampled as a [`Sampling`] says.

use image::RgbaImage;
use kui_records::{Paint, PaletteEntry};
use resvg::tiny_skia::{FillRule, Mask, Path, Transform};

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

/// How an anti-aliased outline is sampled into each pixel's coverage.
///
/// tiny-skia supersamples a pixel four times down and across (its
/// supersample shift of 2), so an edge through a pixel can be off by about
/// an eighth of the pixel: too coarse to judge shallow lines a pixel wide,
/// whose every pixel is an edge pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sampling {
    /// tiny-skia's own anti-aliasing: four rows and four columns a pixel.
    #[default]
    Native,
    /// The outline drawn [`FINE`] times larger in each direction, and a
    /// pixel's coverage the mean of its `FINE` × `FINE` pixels there: 32
    /// rows and columns a pixel. Coverage is linear in light, so the mean
    /// taken before a pixel's one blend is the mean of its blended parts in
    /// linear light, for a shape over what is under it (never a mean of
    /// stored sRGB bytes). A pixel that a row's clip also cuts takes its
    /// coverage times its clip share, as under `Native`: a product of two
    /// means, not the mean of their product.
    Fine,
}

/// How many times larger [`Sampling::Fine`] draws an outline, in each
/// direction.
pub const FINE: u32 = 8;

/// Device pixels a side of the tiles [`Sampling::Fine`] draws an outline
/// in: a tile's mask is 512 × 512 texels (256 KB), where one mask for a
/// 2,000 × 1,200 frame at 8 times would take 154 MB, and its fixed-point
/// runs stay short.
const TILE: i32 = 64;

impl Sampling {
    /// How many times larger an outline is drawn: 1, or [`FINE`].
    pub(crate) const fn factor(self) -> u32 {
        match self {
            Self::Native => 1,
            Self::Fine => FINE,
        }
    }
}

/// tiny-skia's coverage of `path`, mapped to device pixels by `transform`,
/// over `area` cut to `frame`: anti-aliased and sampled as `sampling` says
/// when `smooth`, else 0 or 1 by pixel centre (as the shaders test a hard
/// edge, whatever the sampling).
pub(crate) fn fill_path(
    path: &Path,
    transform: Transform,
    area: PixelRect,
    frame: PixelRect,
    smooth: bool,
    sampling: Sampling,
) -> Coverage {
    let area = area.intersect(frame);
    if area.is_empty() {
        return Coverage::empty();
    }
    if smooth && sampling == Sampling::Fine {
        return fill_fine(path, transform, area);
    }
    let Some(mut mask) = Mask::new(area.width() as u32, area.height() as u32) else {
        return Coverage::empty();
    };
    let shifted = transform.post_translate(-area.left as f32, -area.top as f32);
    mask.fill_path(path, FillRule::Winding, smooth, shifted);
    let mut coverage = Coverage::zeroed(area);
    // Both are row-major over `area`.
    for (value, byte) in coverage.values.iter_mut().zip(mask.data()) {
        *value = f32::from(*byte) / 255.0;
    }
    coverage
}

/// [`fill_path`] under [`Sampling::Fine`], tile by tile over a non-empty
/// `area`: each tile's outline drawn [`FINE`] times larger into one mask,
/// and each pixel the mean of its `FINE` × `FINE` texels.
fn fill_fine(path: &Path, transform: Transform, area: PixelRect) -> Coverage {
    let fine = FINE as usize;
    let side = TILE as usize * fine;
    let Some(mut mask) = Mask::new(side as u32, side as u32) else {
        return Coverage::empty();
    };
    let whole = (255 * FINE * FINE) as f32;
    let mut coverage = Coverage::zeroed(area);
    // The outline's device box, a pixel wider each way: a tile outside it
    // has no ink, and is neither cleared nor filled.
    let Some(reach) = path
        .clone()
        .transform(transform)
        .map(|placed| placed.bounds())
    else {
        return coverage;
    };
    let reach =
        PixelRect::touched_by([reach.left(), reach.top(), reach.right(), reach.bottom()]).outset(1);
    for top in (area.top..area.bottom).step_by(TILE as usize) {
        for left in (area.left..area.right).step_by(TILE as usize) {
            if PixelRect::new(left, top, left + TILE, top + TILE)
                .intersect(reach)
                .is_empty()
            {
                continue;
            }
            mask.clear();
            let placed = transform
                .post_translate(-left as f32, -top as f32)
                .post_scale(FINE as f32, FINE as f32);
            mask.fill_path(path, FillRule::Winding, true, placed);
            let texels = mask.data();
            for y in top..(top + TILE).min(area.bottom) {
                for x in left..(left + TILE).min(area.right) {
                    let first = (y - top) as usize * fine * side + (x - left) as usize * fine;
                    let sum: u32 = (0..fine)
                        .flat_map(|row| &texels[first + row * side..first + row * side + fine])
                        .map(|&texel| u32::from(texel))
                        .sum();
                    coverage.set(x, y, sum as f32 / whole);
                }
            }
        }
    }
    coverage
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

/// An sRGB-encoded byte decoded to linear, as a texture read does: the
/// product's table ([`kui_types::srgb8_to_linear`]).
pub fn decode(byte: u8) -> f32 {
    kui_types::srgb8_to_linear(byte)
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
        // The palette's decode, the byte table's ([`decode`]).
        Some(Paint::Literal(color)) => PaletteEntry::from_color(color).rgba,
        Some(Paint::Palette { slot, alpha }) => {
            let entry = palette.get(usize::from(slot)).copied().unwrap_or_default();
            entry.rgba.map(|c| c * f32::from(alpha) / 255.0)
        }
        None => [0.0; 4],
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// The corners of a straight stroke with butt ends: `length` long and
    /// `width` wide, centred on `centre`, turned `degrees` from the x axis.
    pub(crate) fn slab(centre: [f64; 2], degrees: f64, length: f64, width: f64) -> [[f64; 2]; 4] {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let along = [cos * length * 0.5, sin * length * 0.5];
        let across = [-sin * width * 0.5, cos * width * 0.5];
        let corner = |a: f64, b: f64| {
            [
                centre[0] + a * along[0] + b * across[0],
                centre[1] + a * along[1] + b * across[1],
            ]
        };
        [
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ]
    }

    fn path_of(corners: &[[f64; 2]]) -> Path {
        let mut builder = resvg::tiny_skia::PathBuilder::new();
        builder.move_to(corners[0][0] as f32, corners[0][1] as f32);
        for corner in &corners[1..] {
            builder.line_to(corner[0] as f32, corner[1] as f32);
        }
        builder.close();
        builder.finish().expect("a closed outline")
    }

    /// The exact share of pixel `(x, y)` inside the convex polygon
    /// `corners` (at least three, the first three not in a line, so their
    /// turn gives its orientation): the pixel's square cut by each of its
    /// sides in turn
    /// (Sutherland-Hodgman), then its area by the shoelace formula, in f64
    /// and with no rasterizer.
    pub(crate) fn exact_share(corners: &[[f64; 2]], x: i32, y: i32) -> f64 {
        let (x, y) = (f64::from(x), f64::from(y));
        let mut kept = vec![[x, y], [x + 1.0, y], [x + 1.0, y + 1.0], [x, y + 1.0]];
        let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| {
            (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
        };
        let turn = cross(corners[0], corners[1], corners[2]).signum();
        for (i, &from) in corners.iter().enumerate() {
            let to = corners[(i + 1) % corners.len()];
            let side = |p: [f64; 2]| cross(from, to, p) * turn;
            let mut next = Vec::with_capacity(kept.len() + 1);
            for (j, &p) in kept.iter().enumerate() {
                let q = kept[(j + 1) % kept.len()];
                let (sp, sq) = (side(p), side(q));
                if sp >= 0.0 {
                    next.push(p);
                }
                if (sp >= 0.0) != (sq >= 0.0) {
                    let t = sp / (sp - sq);
                    next.push([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]);
                }
            }
            kept = next;
            if kept.is_empty() {
                return 0.0;
            }
        }
        let twice: f64 = (0..kept.len())
            .map(|i| {
                let (a, b) = (kept[i], kept[(i + 1) % kept.len()]);
                a[0] * b[1] - b[0] * a[1]
            })
            .sum();
        twice.abs() * 0.5
    }

    /// The worst and the mean difference, in levels (coverage times 255),
    /// of `coverage` from the exact shares of `corners` over `frame`: the
    /// mean over the pixels the outline's edge crosses.
    fn levels_off(coverage: &Coverage, corners: &[[f64; 2]], frame: PixelRect) -> (f64, f64) {
        let (mut worst, mut sum, mut edges) = (0.0f64, 0.0, 0u32);
        for y in frame.top..frame.bottom {
            for x in frame.left..frame.right {
                let exact = exact_share(corners, x, y);
                let off = (f64::from(coverage.at(x, y)) - exact).abs() * 255.0;
                worst = worst.max(off);
                if exact > 0.0 && exact < 1.0 {
                    sum += off;
                    edges += 1;
                }
            }
        }
        (worst, sum / f64::from(edges.max(1)))
    }

    #[test]
    fn the_exact_share_of_a_pixel_is_its_area_inside() {
        let square = [[1.0, 1.0], [3.0, 1.0], [3.0, 3.0], [1.0, 3.0]];
        assert_eq!(exact_share(&square, 1, 1), 1.0);
        assert_eq!(exact_share(&square, 0, 0), 0.0);
        let half = [[0.0, 0.5], [4.0, 0.5], [4.0, 2.0], [0.0, 2.0]];
        assert!((exact_share(&half, 1, 0) - 0.5).abs() < 1e-12);
        // A triangle cutting the pixel's diagonal, wound the other way.
        let triangle = [[0.0, 0.0], [0.0, 1.0], [1.0, 0.0]];
        assert!((exact_share(&triangle, 0, 0) - 0.5).abs() < 1e-12);
    }

    /// Calibration (2026-12-15, F-1.13 D-ref): every slope, width and
    /// phase below, worst and mean edge difference from the exact area.
    /// Read: fine worst 3.73, mean 1.65 levels; native worst 32.22, mean
    /// 15.33. The bounds keep about 1.5 times fine's reading, far under
    /// native's. Native sampling is read beside it and must be worse, or
    /// the mode would be needless.
    pub(crate) const FINE_WORST: f64 = 6.0;
    const FINE_MEAN: f64 = 2.5;

    #[test]
    fn fine_sampling_finds_the_exact_area_of_shallow_lines() {
        let frame = PixelRect::frame(64, 40);
        let (mut fine_worst, mut fine_mean) = (0.0f64, 0.0f64);
        let (mut native_worst, mut native_mean) = (0.0f64, 0.0f64);
        for degrees in [0.5, 1.0, 2.0, 3.0, 5.0, 10.0, 20.0, 45.0, 80.0] {
            for width in [0.5, 1.0, 1.5, 2.0] {
                for phase in [0.0, 0.3, 0.55] {
                    let corners = slab([32.0 + phase, 20.0 + phase * 0.7], degrees, 30.0, width);
                    let path = path_of(&corners);
                    let identity = Transform::identity();
                    let fine = fill_path(&path, identity, frame, frame, true, Sampling::Fine);
                    let native = fill_path(&path, identity, frame, frame, true, Sampling::Native);
                    let (worst, mean) = levels_off(&fine, &corners, frame);
                    assert!(
                        worst <= FINE_WORST && mean <= FINE_MEAN,
                        "fine at {degrees} degrees, width {width}, phase {phase}: \
                         worst {worst:.2}, mean {mean:.2} levels"
                    );
                    (fine_worst, fine_mean) = (fine_worst.max(worst), fine_mean.max(mean));
                    let (worst, mean) = levels_off(&native, &corners, frame);
                    (native_worst, native_mean) = (native_worst.max(worst), native_mean.max(mean));
                }
            }
        }
        println!(
            "fine: worst {fine_worst:.2}, mean {fine_mean:.2}; \
             native: worst {native_worst:.2}, mean {native_mean:.2} levels"
        );
        assert!(
            native_worst > fine_worst && native_mean > fine_mean,
            "native sampling is no worse: fine {fine_worst:.2}/{fine_mean:.2}, \
             native {native_worst:.2}/{native_mean:.2}"
        );
    }

    #[test]
    fn fine_tiles_meet_without_a_seam() {
        // A 1 degree line across five tiles, and a block over four.
        let frame = PixelRect::frame(320, 150);
        let line = slab([160.0, 20.3], 1.0, 300.0, 1.0);
        let block = [
            [10.25, 40.5],
            [150.75, 40.5],
            [150.75, 140.0],
            [10.25, 140.0],
        ];
        for corners in [&line[..], &block[..]] {
            let path = path_of(corners);
            let fine = fill_path(
                &path,
                Transform::identity(),
                frame,
                frame,
                true,
                Sampling::Fine,
            );
            let (worst, mean) = levels_off(&fine, corners, frame);
            assert!(
                worst <= FINE_WORST && mean <= FINE_MEAN,
                "{worst:.2} {mean:.2}"
            );
        }
        let path = path_of(&block);
        let fine = fill_path(
            &path,
            Transform::identity(),
            frame,
            frame,
            true,
            Sampling::Fine,
        );
        // Whole pixels either side of the seams at 64 and 128 are whole.
        for (x, y) in [(63, 64), (64, 63), (64, 64), (127, 128), (128, 127)] {
            assert_eq!(fine.at(x, y), 1.0, "({x}, {y})");
        }
        assert_eq!(fine.at(5, 60), 0.0);
        // Tiles start at the area's corner, not at the frame's: from (7,
        // 37) the seams fall at x 71 and 135 and y 101, and every pixel
        // reads as it does with tiles from (0, 0).
        for corners in [&line[..], &block[..]] {
            let path = path_of(corners);
            let from_zero = fill_path(
                &path,
                Transform::identity(),
                frame,
                frame,
                true,
                Sampling::Fine,
            );
            let area = PixelRect::new(7, 37, 160, 145);
            let offset = fill_path(
                &path,
                Transform::identity(),
                area,
                frame,
                true,
                Sampling::Fine,
            );
            assert_eq!(offset.area(), area);
            for y in area.top..area.bottom {
                for x in area.left..area.right {
                    let (a, b) = (from_zero.at(x, y), offset.at(x, y));
                    assert!((a - b).abs() <= 1e-6, "({x}, {y}): {a} and {b}");
                }
            }
        }
    }

    #[test]
    fn a_one_pixel_shift_fails_the_fine_reference() {
        // The positive control: the reference must see a line a pixel off.
        let frame = PixelRect::frame(64, 40);
        let corners = slab([32.0, 20.3], 2.0, 30.0, 1.0);
        let moved = slab([32.0, 21.3], 2.0, 30.0, 1.0);
        let fine = fill_path(
            &path_of(&moved),
            Transform::identity(),
            frame,
            frame,
            true,
            Sampling::Fine,
        );
        let (worst, mean) = levels_off(&fine, &corners, frame);
        assert!(worst > 200.0 && mean > 50.0, "{worst:.2} {mean:.2}");
    }

    #[test]
    fn hard_edges_and_transforms_sample_alike_in_either_mode() {
        let frame = PixelRect::frame(16, 16);
        let corners = [[2.3, 3.6], [11.5, 3.6], [11.5, 9.2], [2.3, 9.2]];
        let path = path_of(&corners);
        let hard =
            |sampling| fill_path(&path, Transform::identity(), frame, frame, false, sampling);
        let (native, fine) = (hard(Sampling::Native), hard(Sampling::Fine));
        for y in 0..16 {
            for x in 0..16 {
                assert_eq!(native.at(x, y), fine.at(x, y), "({x}, {y})");
            }
        }
        // A transform maps the outline before it is drawn 8 times larger:
        // a unit square scaled by 4 and moved covers its 4 × 4 pixels.
        let unit = path_of(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        let placed = Transform::from_scale(4.0, 4.0).post_translate(5.0, 6.0);
        let fine = fill_path(&unit, placed, frame, frame, true, Sampling::Fine);
        assert_eq!(
            (fine.at(5, 6), fine.at(8, 9), fine.at(9, 9), fine.at(4, 6)),
            (1.0, 1.0, 0.0, 0.0)
        );
        // An area cut by the frame keeps only the frame's pixels.
        let cut = fill_path(
            &unit,
            placed,
            PixelRect::new(-4, -4, 40, 40),
            frame,
            true,
            Sampling::Fine,
        );
        assert_eq!(cut.area(), frame);
        assert_eq!(Sampling::default().factor(), 1);
        assert_eq!(Sampling::Fine.factor(), FINE);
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
