//! Glyphs: a coverage raster placed as the glyph kind places it, from
//! plain inputs (the oracle cannot reach the text crate). An RGBA slot
//! draws nothing, as in the glyph kind, which does not draw colour rasters
//! yet.
//!
//! The raster's coverage bytes are the glyph's coverage: there is no
//! rasterizer to judge here, only the placement, the texel each pixel
//! reads, the filter of a transformed row, the tint and the blend. Under a
//! row whose linear part is the scale times the identity, each pixel reads
//! the one texel its centre lies on, from the glyph's whole device pixel
//! (on each axis the pixel its raster key's subpixel bin was taken from,
//! `whole_pixel`; with SNAP the nearest pixel edge) plus the bearing.
//! Under any other row the raster maps through the part over the scale,
//! and each pixel whose centre maps back inside the raster's box reads four
//! texels bilinearly, those past the raster reading 0. The row's clip is
//! applied by the caller, as for every kind.

use kui_records::{GlyphRec, Record, RowResolved, SlotFormat, flags};

use crate::canvas::{Coverage, PixelRect};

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
    /// What its texels are; an RGBA slot draws nothing.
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

/// A slot's raster, read texel by texel.
struct Texels<'a> {
    width: i32,
    height: i32,
    coverage: &'a [u8],
}

impl Texels<'_> {
    /// Texel (`x`, `y`)'s coverage, 0 outside the raster.
    fn at(&self, x: i32, y: i32) -> f32 {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            0.0
        } else {
            f32::from(self.coverage[(y * self.width + x) as usize]) / 255.0
        }
    }

    /// The bilinear coverage at `point`, in texels from the raster's
    /// top-left corner: the four texels about it, those outside reading 0.
    fn filtered(&self, point: [f32; 2]) -> f32 {
        // From the first texel's centre.
        let [u, v] = [point[0] - 0.5, point[1] - 0.5];
        let [left, top] = [u.floor(), v.floor()];
        let [across, down] = [u - left, v - top];
        let (x, y) = (left as i32, top as i32);
        let upper = self.at(x, y) * (1.0 - across) + self.at(x + 1, y) * across;
        let lower = self.at(x, y + 1) * (1.0 - across) + self.at(x + 1, y + 1) * across;
        upper * (1.0 - down) + lower * down
    }
}

/// The glyph's coverage over the canvas `area`, or `None` when it draws
/// nothing.
pub(crate) fn coverage(
    glyph: &GlyphRec,
    row: &RowResolved,
    glyphs: &Glyphs<'_>,
    area: PixelRect,
) -> Option<Coverage> {
    let slot = glyphs.slots.get(glyph.slot.index() as usize)?;
    let [width, height] = slot.size;
    if slot.generation == 0
        || slot.generation != glyph.slot.generation()
        || slot.format != SlotFormat::Coverage
        || width == 0
        || height == 0
        || slot.pixels.len() != usize::from(width) * usize::from(height)
    {
        return None;
    }
    let texels = Texels {
        width: i32::from(width),
        height: i32::from(height),
        coverage: slot.pixels,
    };
    let size = [f32::from(width), f32::from(height)];
    let [ex, ey, shift] = row.affine;
    let mut origin = [
        ex[0] * glyph.origin[0] + ey[0] * glyph.origin[1] + shift[0],
        ex[1] * glyph.origin[0] + ey[1] * glyph.origin[1] + shift[1],
    ];
    let bearing = slot.bearing.map(f32::from);
    let scale = glyphs.scale;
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
        let mut cover = Coverage::zeroed(pixels);
        for y in pixels.top..pixels.bottom {
            for x in pixels.left..pixels.right {
                let along = [x as f32 + 0.5 - corner[0], y as f32 + 0.5 - corner[1]];
                let texel = texels.at(along[0].floor() as i32, along[1].floor() as i32);
                cover.set(x, y, texel);
            }
        }
        return Some(cover);
    }
    transformed(&texels, size, origin, bearing, [ex, ey], scale, area)
}

/// The transformed path: the raster mapped through the row's linear part
/// over the scale from the unsnapped origin plus the mapped bearing. Each
/// pixel whose centre maps back inside the raster's box reads it filtered;
/// no other pixel is covered.
fn transformed(
    texels: &Texels<'_>,
    size: [f32; 2],
    origin: [f32; 2],
    bearing: [f32; 2],
    [ex, ey]: [[f32; 2]; 2],
    scale: f32,
    area: PixelRect,
) -> Option<Coverage> {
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
    let mut cover = Coverage::zeroed(pixels);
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
