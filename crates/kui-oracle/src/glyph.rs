//! Glyphs: a coverage raster placed as the glyph kind places it, from
//! plain inputs (the oracle cannot reach the text crate).
//!
//! The raster's coverage bytes are the glyph's coverage: there is no
//! rasterizer to judge here, only the placement, the texel each pixel
//! reads, the filter of a transformed row, the tint and the blend. Under a
//! row whose linear part is the scale times the identity, each pixel reads
//! the one texel its centre lies on, from the snapped (with SNAP) device
//! origin plus the bearing. Under any other row the raster maps through the
//! part over the scale, and each pixel's centre maps back and reads four
//! texels bilinearly, those past the raster reading 0. Row clips are not
//! applied.

use kui_records::{GlyphRec, Record, RowResolved, flags};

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
    /// w × h coverage bytes, rows top to bottom.
    pub coverage: &'a [u8],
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

/// The glyph's coverage over the canvas `area`, or `None` when it draws
/// nothing.
pub(crate) fn coverage(
    glyph: &GlyphRec,
    row: &RowResolved,
    glyphs: &Glyphs<'_>,
    area: PixelRect,
) -> Option<Coverage> {
    let slot = glyphs.slots.get(glyph.slot.index() as usize)?;
    let [w, h] = slot.size;
    if slot.generation == 0
        || slot.generation != glyph.slot.generation()
        || w == 0
        || h == 0
        || slot.coverage.len() != usize::from(w) * usize::from(h)
    {
        return None;
    }
    let [ex, ey, t] = row.affine;
    let device = |p: [f32; 2]| {
        [
            ex[0] * p[0] + ey[0] * p[1] + t[0],
            ex[1] * p[0] + ey[1] * p[1] + t[1],
        ]
    };
    let mut origin = device(glyph.origin);
    let bearing = slot.bearing.map(f32::from);
    let (w, h) = (i32::from(w), i32::from(h));
    let texel = |x: i32, y: i32| {
        if x < 0 || y < 0 || x >= w || y >= h {
            0.0
        } else {
            f32::from(slot.coverage[(y * w + x) as usize]) / 255.0
        }
    };
    let scale = glyphs.scale;
    let tolerance = scale.abs() * SCALE_EPSILON;
    let normal = (ex[0] - scale).abs() <= tolerance
        && ex[1].abs() <= tolerance
        && ey[0].abs() <= tolerance
        && (ey[1] - scale).abs() <= tolerance;
    if normal {
        if glyph.flags() & flags::SNAP != 0 {
            origin = origin.map(|v| (v + 0.5).floor());
        }
        let corner = [origin[0] + bearing[0], origin[1] + bearing[1]];
        let pixels = PixelRect::touched_by([
            corner[0],
            corner[1],
            corner[0] + w as f32,
            corner[1] + h as f32,
        ])
        .intersect(area);
        let mut cover = Coverage::zeroed(pixels);
        for y in pixels.top..pixels.bottom {
            for x in pixels.left..pixels.right {
                let d = [x as f32 + 0.5 - corner[0], y as f32 + 0.5 - corner[1]];
                cover.set(x, y, texel(d[0].floor() as i32, d[1].floor() as i32));
            }
        }
        return Some(cover);
    }
    let mx = [ex[0] / scale, ex[1] / scale];
    let my = [ey[0] / scale, ey[1] / scale];
    let det = mx[0] * my[1] - my[0] * mx[1];
    if det.abs() <= 0.0 || !det.is_finite() {
        return None;
    }
    let corner = [
        origin[0] + mx[0] * bearing[0] + my[0] * bearing[1],
        origin[1] + mx[1] * bearing[0] + my[1] * bearing[1],
    ];
    let at = |u: f32, v: f32| {
        [
            corner[0] + mx[0] * u + my[0] * v,
            corner[1] + mx[1] * u + my[1] * v,
        ]
    };
    // The raster grown by a texel each side, as the strip is.
    let ends = [
        at(-1.0, -1.0),
        at(w as f32 + 1.0, -1.0),
        at(-1.0, h as f32 + 1.0),
        at(w as f32 + 1.0, h as f32 + 1.0),
    ];
    let lo = ends
        .iter()
        .fold([f32::MAX; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
    let hi = ends
        .iter()
        .fold([f32::MIN; 2], |m, p| [m[0].max(p[0]), m[1].max(p[1])]);
    let pixels = PixelRect::touched_by([lo[0], lo[1], hi[0], hi[1]]).intersect(area);
    let inverse = [my[1] / det, -mx[1] / det, -my[0] / det, mx[0] / det];
    let mut cover = Coverage::zeroed(pixels);
    for y in pixels.top..pixels.bottom {
        for x in pixels.left..pixels.right {
            let d = [x as f32 + 0.5 - corner[0], y as f32 + 0.5 - corner[1]];
            let r = [
                inverse[0] * d[0] + inverse[2] * d[1] - 0.5,
                inverse[1] * d[0] + inverse[3] * d[1] - 0.5,
            ];
            let base = [r[0].floor(), r[1].floor()];
            let f = [r[0] - base[0], r[1] - base[1]];
            let (tx, ty) = (base[0] as i32, base[1] as i32);
            let top = texel(tx, ty) * (1.0 - f[0]) + texel(tx + 1, ty) * f[0];
            let bottom = texel(tx, ty + 1) * (1.0 - f[0]) + texel(tx + 1, ty + 1) * f[0];
            cover.set(x, y, top * (1.0 - f[1]) + bottom * f[1]);
        }
    }
    Some(cover)
}

/// The record's row index.
pub(crate) fn row(glyph: &GlyphRec) -> u32 {
    Record::row(glyph)
}
