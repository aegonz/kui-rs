//! Glyphs: a raster placed as the glyph kind places it, from plain inputs
//! (the oracle cannot reach the text crate). A coverage raster is tinted by
//! the glyph's paint; an RGBA raster (straight alpha, sRGB-encoded) draws
//! its own colour, decoded to linear premultiplied light texel by texel,
//! faded by the paint's alpha and the row's opacity.
//!
//! The raster's bytes are the glyph's: there is no rasterizer to judge
//! here, only the placement, the texel each pixel reads, the decode, the
//! filter of a transformed row, the tint and the blend. Under a
//! row whose linear part is the scale times the identity, each pixel reads
//! the one texel its centre lies on, from the glyph's whole device pixel
//! (on each axis the pixel its raster key's subpixel bin was taken from,
//! `whole_pixel`; with SNAP the nearest pixel edge) plus the bearing.
//! Under any other row the raster maps through the part over the scale,
//! and each pixel whose centre maps back inside the raster's box reads four
//! texels bilinearly, those past the raster reading 0. The row's clip is
//! applied by the caller, as for every kind.

use kui_records::{GlyphRec, Record, RowResolved, SlotFormat, flags};

use crate::canvas::{Coverage, PixelRect, decode};

/// One slot of a window's slot table, as the oracle draws it: the raster
/// it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphSlot<'a> {
    /// The generation a record must hold to draw it; 0 draws nothing.
    pub generation: u8,
    /// w and h, device pixels.
    pub size: [u16; 2],
    /// The offset from the glyph's whole device pixel to the raster's
    /// top-left, x and y, y down, device pixels.
    pub bearing: [i16; 2],
    /// What its texels are: coverage, tinted by the paint, or RGBA, its own
    /// colour.
    pub format: SlotFormat,
    /// w × h texels, rows top to bottom, at the format's
    /// [`SlotFormat::bytes_per_texel`].
    pub pixels: &'a [u8],
}

/// What glyph records draw from: the window's scale (device pixels per
/// root unit) and its slots by index.
#[derive(Clone, Copy, Debug, Default)]
pub struct Glyphs<'a> {
    /// Device pixels per root unit.
    pub scale: f32,
    /// The slots, by slot index; a record whose slot is missing draws
    /// nothing.
    pub slots: &'a [GlyphSlot<'a>],
}

/// How far a row's linear part may be from the scale times the identity,
/// relative to the scale: the shader's own test.
const SCALE_EPSILON: f32 = 1.0e-5;

/// Whether a row's axes `ex` and `ey` are `scale` times the identity,
/// within [`SCALE_EPSILON`]: where a glyph run, and a line that snaps only
/// on scale, snap.
pub(crate) fn on_scale(ex: [f32; 2], ey: [f32; 2], scale: f32) -> bool {
    let tolerance = scale.abs() * SCALE_EPSILON;
    (ex[0] - scale).abs() <= tolerance
        && ex[1].abs() <= tolerance
        && ey[0].abs() <= tolerance
        && (ey[1] - scale).abs() <= tolerance
}

/// The largest a transformed part's terms and its inverse's may be: the
/// shader's `GLYPH_FINITE`.
const FINITE: f32 = 1.0e18;

/// The whole pixel a coordinate's subpixel bin was taken from: kui-types'
/// `subpixel_split` (cosmic-text's `SubpixelBin::new`), which the shader's
/// `glyph_whole` copies step for step. `v` rounds to the nearest quarter,
/// ties away from zero (a fraction of 7/8 and above carries into the next
/// pixel; -0.125 is bin 3 of pixel -1), and the quarters floor by four.
/// From 2^23 up every float is whole, and NaN and the infinities stay as
/// they are (a NaN origin draws nothing), as the shader reads them from
/// the exponent's bits.
fn whole_pixel(v: f32) -> f32 {
    if (v.to_bits() >> 23) & 0xff >= 150 {
        return v;
    }
    kui_types::subpixel_split(v).0 as f32
}

/// A texel as the glyph kind reads it: a coverage byte as 0..=1, or an
/// RGBA texel as linear premultiplied light.
pub(crate) trait Texel: Copy {
    /// A texel past the raster.
    const ZERO: Self;
    /// `a` towards `b` by `t`, the shader's `mix`: `a * (1 - t) + b * t`.
    fn mix(a: Self, b: Self, t: f32) -> Self;
}

impl Texel for f32 {
    const ZERO: Self = 0.0;

    fn mix(a: Self, b: Self, t: f32) -> Self {
        a * (1.0 - t) + b * t
    }
}

impl Texel for [f32; 4] {
    const ZERO: Self = [0.0; 4];

    fn mix(a: Self, b: Self, t: f32) -> Self {
        [0, 1, 2, 3].map(|c| a[c] * (1.0 - t) + b[c] * t)
    }
}

/// Coverage byte `index` of a coverage raster.
fn coverage_texel(bytes: &[u8], index: usize) -> f32 {
    f32::from(bytes[index]) / 255.0
}

/// RGBA texel `index` of an RGBA raster (R G B A, straight alpha,
/// sRGB-encoded), decoded to linear premultiplied light before any filter,
/// as the shader decodes it.
fn rgba_texel(bytes: &[u8], index: usize) -> [f32; 4] {
    let texel = &bytes[index * 4..index * 4 + 4];
    let alpha = f32::from(texel[3]) / 255.0;
    [
        decode(texel[0]) * alpha,
        decode(texel[1]) * alpha,
        decode(texel[2]) * alpha,
        alpha,
    ]
}

/// A slot's raster, read texel by texel.
struct Texels<'a, T> {
    width: i32,
    height: i32,
    bytes: &'a [u8],
    read: fn(&[u8], usize) -> T,
}

impl<T: Texel> Texels<'_, T> {
    /// Texel (`x`, `y`), [`Texel::ZERO`] outside the raster.
    fn at(&self, x: i32, y: i32) -> T {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            T::ZERO
        } else {
            (self.read)(self.bytes, (y * self.width + x) as usize)
        }
    }

    /// The bilinear texel at `point`, in texels from the raster's top-left
    /// corner: the four texels about it, those outside reading 0.
    fn filtered(&self, point: [f32; 2]) -> T {
        // From the first texel's centre.
        let [u, v] = [point[0] - 0.5, point[1] - 0.5];
        let [left, top] = [u.floor(), v.floor()];
        let [across, down] = [u - left, v - top];
        let (x, y) = (left as i32, top as i32);
        let upper = T::mix(self.at(x, y), self.at(x + 1, y), across);
        let lower = T::mix(self.at(x, y + 1), self.at(x + 1, y + 1), across);
        T::mix(upper, lower, down)
    }
}

/// What a glyph draws over the canvas: per pixel, its coverage (a coverage
/// raster, tinted by the paint) or its own colour (an RGBA raster).
pub(crate) enum Drawn {
    /// A coverage raster's coverage.
    Coverage(Coverage),
    /// An RGBA raster's colour, linear premultiplied, by pixel.
    Rgba(Placed<[f32; 4]>),
}

/// Values over a [`PixelRect`], row by row.
pub(crate) struct Placed<T> {
    area: PixelRect,
    values: Vec<T>,
}

impl<T: Texel> Placed<T> {
    fn zeroed(area: PixelRect) -> Self {
        let area = if area.is_empty() {
            PixelRect::new(0, 0, 0, 0)
        } else {
            area
        };
        Self {
            area,
            values: vec![T::ZERO; (area.width() * area.height()) as usize],
        }
    }

    fn set(&mut self, x: i32, y: i32, value: T) {
        if self.area.contains(x, y) {
            let index = (y - self.area.top) * self.area.width() + (x - self.area.left);
            self.values[index as usize] = value;
        }
    }

    /// The pixels it holds a value for.
    pub(crate) const fn area(&self) -> PixelRect {
        self.area
    }

    /// Pixel (`x`, `y`)'s value; [`Texel::ZERO`] outside the area.
    pub(crate) fn at(&self, x: i32, y: i32) -> T {
        if self.area.contains(x, y) {
            let index = (y - self.area.top) * self.area.width() + (x - self.area.left);
            self.values[index as usize]
        } else {
            T::ZERO
        }
    }
}

/// What the glyph draws over the canvas `area`, or `None` when it draws
/// nothing.
pub(crate) fn drawn(
    glyph: &GlyphRec,
    row: &RowResolved,
    glyphs: &Glyphs<'_>,
    area: PixelRect,
) -> Option<Drawn> {
    let slot = glyphs.slots.get(glyph.slot.index() as usize)?;
    let [width, height] = slot.size;
    let texels = usize::from(width) * usize::from(height);
    if slot.generation == 0
        || slot.generation != glyph.slot.generation()
        || width == 0
        || height == 0
        || slot.pixels.len() != texels * slot.format.bytes_per_texel() as usize
    {
        return None;
    }
    let (width, height) = (i32::from(width), i32::from(height));
    match slot.format {
        SlotFormat::Coverage => {
            let texels = Texels {
                width,
                height,
                bytes: slot.pixels,
                read: coverage_texel,
            };
            let placed = place(glyph, row, slot.bearing, glyphs.scale, &texels, area)?;
            let mut cover = Coverage::zeroed(placed.area);
            for y in placed.area.top..placed.area.bottom {
                for x in placed.area.left..placed.area.right {
                    cover.set(x, y, placed.at(x, y));
                }
            }
            Some(Drawn::Coverage(cover))
        }
        SlotFormat::Rgba8 => {
            let texels = Texels {
                width,
                height,
                bytes: slot.pixels,
                read: rgba_texel,
            };
            place(glyph, row, slot.bearing, glyphs.scale, &texels, area).map(Drawn::Rgba)
        }
    }
}

/// The raster's texels placed as the glyph kind places them, over the
/// canvas `area`, or `None` when the glyph draws nothing.
fn place<T: Texel>(
    glyph: &GlyphRec,
    row: &RowResolved,
    bearing: [i16; 2],
    scale: f32,
    texels: &Texels<'_, T>,
    area: PixelRect,
) -> Option<Placed<T>> {
    let size = [texels.width as f32, texels.height as f32];
    let [ex, ey, shift] = row.affine;
    let mut origin = [
        ex[0] * glyph.origin[0] + ey[0] * glyph.origin[1] + shift[0],
        ex[1] * glyph.origin[0] + ey[1] * glyph.origin[1] + shift[1],
    ];
    let bearing = bearing.map(f32::from);
    if on_scale(ex, ey, scale) {
        origin = if glyph.flags() & flags::SNAP != 0 {
            origin.map(|v| (v + 0.5).floor())
        } else {
            origin.map(whole_pixel)
        };
        let corner = [origin[0] + bearing[0], origin[1] + bearing[1]];
        let pixels = PixelRect::touched_by([
            corner[0],
            corner[1],
            corner[0] + size[0],
            corner[1] + size[1],
        ])
        .intersect(area);
        let mut placed = Placed::zeroed(pixels);
        for y in pixels.top..pixels.bottom {
            for x in pixels.left..pixels.right {
                let along = [x as f32 + 0.5 - corner[0], y as f32 + 0.5 - corner[1]];
                let texel = texels.at(along[0].floor() as i32, along[1].floor() as i32);
                placed.set(x, y, texel);
            }
        }
        return Some(placed);
    }
    transformed(texels, size, origin, bearing, [ex, ey], scale, area)
}

/// The transformed path: the raster mapped through the row's linear part
/// over the scale from the unsnapped origin plus the mapped bearing. Each
/// pixel whose centre maps back inside the raster's box reads it filtered;
/// no other pixel is covered.
fn transformed<T: Texel>(
    texels: &Texels<'_, T>,
    size: [f32; 2],
    origin: [f32; 2],
    bearing: [f32; 2],
    [ex, ey]: [[f32; 2]; 2],
    scale: f32,
    area: PixelRect,
) -> Option<Placed<T>> {
    // Device pixels per texel along each texel axis.
    let across = [ex[0] / scale, ex[1] / scale];
    let down = [ey[0] / scale, ey[1] / scale];
    let det = across[0] * down[1] - down[0] * across[1];
    // The inverse of [across down], by columns.
    let inverse = [
        down[1] / det,
        -across[1] / det,
        -down[0] / det,
        across[0] / det,
    ];
    // The shader's bound: a singular, non-finite or near-singular part
    // draws nothing (a NaN determinant makes a NaN inverse).
    let finite = |terms: [f32; 4]| terms.iter().all(|t| t.abs() < FINITE);
    if det.abs() <= 0.0 || !finite(inverse) || !finite([across[0], across[1], down[0], down[1]]) {
        return None;
    }
    let map = |u: f32, v: f32| {
        [
            origin[0] + across[0] * u + down[0] * v,
            origin[1] + across[1] * u + down[1] * v,
        ]
    };
    let corner = map(bearing[0], bearing[1]);
    let ends = [
        map(bearing[0], bearing[1]),
        map(bearing[0] + size[0], bearing[1]),
        map(bearing[0], bearing[1] + size[1]),
        map(bearing[0] + size[0], bearing[1] + size[1]),
    ];
    let low = ends
        .iter()
        .fold([f32::MAX; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
    let high = ends
        .iter()
        .fold([f32::MIN; 2], |m, p| [m[0].max(p[0]), m[1].max(p[1])]);
    let pixels = PixelRect::touched_by([low[0], low[1], high[0], high[1]]).intersect(area);
    let mut cover = Placed::zeroed(pixels);
    for y in pixels.top..pixels.bottom {
        for x in pixels.left..pixels.right {
            let offset = [x as f32 + 0.5 - corner[0], y as f32 + 0.5 - corner[1]];
            let point = [
                inverse[0] * offset[0] + inverse[2] * offset[1],
                inverse[1] * offset[0] + inverse[3] * offset[1],
            ];
            let inside = (0.0..size[0]).contains(&point[0]) && (0.0..size[1]).contains(&point[1]);
            if inside {
                cover.set(x, y, texels.filtered(point));
            }
        }
    }
    Some(cover)
}

/// The record's row index.
pub(crate) fn row(glyph: &GlyphRec) -> u32 {
    Record::row(glyph)
}

#[cfg(test)]
mod tests {
    use super::whole_pixel;

    /// kui-types' `subpixel_split` table, its whole pixels: each quarter's
    /// middle is its edge, ties go away from zero, and a hair either side
    /// of an edge stays on its side.
    #[test]
    fn the_whole_pixel_is_the_one_the_subpixel_bin_was_taken_from() {
        let cases = [
            (0.0, 0.0),
            (-0.0, 0.0),
            (0.124, 0.0),
            (0.125, 0.0),
            (0.874, 0.0),
            (0.875, 1.0),
            (1.3, 1.0),
            (-0.124, 0.0),
            (-0.125, -1.0),
            (-0.375, -1.0),
            (-0.875, -1.0),
            (-1.3, -2.0),
            (-47.125, -48.0),
            (0.875_f32.next_down(), 0.0),
            ((-0.125_f32).next_up(), 0.0),
            ((-0.875_f32).next_up(), -1.0),
            (1_048_576.0 + 0.875, 1_048_577.0),
            (4_194_303.5, 4_194_303.0),
            (-8_388_607.5, -8_388_608.0),
            (8_388_608.0, 8_388_608.0),
            (-8_388_609.0, -8_388_609.0),
            (1.0e9, 1.0e9),
            (-1.0e9, -1.0e9),
            (f32::INFINITY, f32::INFINITY),
            (f32::NEG_INFINITY, f32::NEG_INFINITY),
        ];
        for (v, want) in cases {
            assert_eq!(whole_pixel(v), want, "{v}");
        }
        assert!(whole_pixel(f32::NAN).is_nan(), "NaN draws nothing");
    }
}
