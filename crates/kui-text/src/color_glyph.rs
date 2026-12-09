//! Colour bitmap glyphs (sbix, CBDT): which strike draws a glyph, what an
//! sbix record holds, and where the image goes.
//!
//! KUI reads and decodes an sbix glyph's image itself: its record
//! ([`Sbix`]), its PNG's header and its decode ([`crate::color_png`]), at
//! the strike's own size. swash still decodes a CBDT glyph's image (a PNG,
//! or a coverage strike's raw bitmap), at the strike's own size, until
//! F-772's second part. KUI does the rest, for swash's own path asks no
//! bound, truncates sizes, cuts origin offsets to 8 bits, reads no `flip`
//! record (108 Apple Color Emoji glyphs a strike) and resizes on straight
//! alpha with a ringing filter:
//!
//! - **The strike** ([`choose_strike`]): the smallest that holds the glyph
//!   at or above the drawn side, `round(k × size)`, so 26.5 px picks 32,
//!   not 26; else the largest that holds it. Strikes hold different glyph
//!   sets, so each is asked. An sbix strike of ppem 0 holds nothing: it
//!   has no scale to draw at.
//! - **The record** ([`Sbix::resolve`]): `png ` with a header the PNG
//!   spec allows ([`PngHeader::read`]: any colour type and bit depth,
//!   interlaced or not), or `dupe` and `flip` naming a `png ` glyph one
//!   level deep (`flip` mirrors it); anything else fails, counted
//!   ([`crate::RasterError::ColorFailed`]). The PNG's size comes from its
//!   own header, and its decode must give that size; the origin offsets
//!   are 16 bits. A `dupe` record is placed by its target's origin offsets
//!   (as swash and other readers place it), a `flip` by its own (no
//!   reference reader reads `flip`).
//! - **CBDT** ([`Cblc`]): KUI reads the strikes, their bit depths and the
//!   image format of the glyph's index subtable before swash decodes
//!   anything. A 32-bit strike draws PNG images (formats 17-19) only; a
//!   1-8-bit strike draws coverage from its raw formats (1, 2, 6, 7, and 5
//!   when its size is its bitmap's); anything else, and an index subtable
//!   of format 4 (swash's search of it does not end) or 5, fails, counted.
//!   One glyph's search reads one walk of the table at most, however its
//!   strikes share their index arrays.
//! - **The box** ([`place`]): one function for the raster and for the ink
//!   box, rounded, never truncated. Apple Color Emoji's images (origin
//!   offsets 0) are centre-anchored as CoreText draws them: side
//!   `round(k × size)`, centre x half the advance after the pen, centre y
//!   0.375 em above the baseline, top-left on a whole pixel. Other faces
//!   use their origin offsets with k = 1.
//! - **Bounds** ([`MAX_SIDE`]): an sbix image, or the box it draws into,
//!   past [`MAX_SIDE`] pixels on a side fails, counted, before it is
//!   decoded (both sizes come from the record); a CBDT image, or its box,
//!   after its decode and before it is resampled. KUI's readers clamp
//!   every count and offset to their table, so a malformed table costs at
//!   most two walks of its own bytes a glyph. These bounds hold for faces
//!   classed [`ColorClass::Bitmap`], the only faces whose bitmaps draw:
//!   swash's colour bitmap path is never asked, so a COLR face's bitmaps
//!   draw nothing (its glyphs draw from COLR or outlines).
//!
//! KUI picks sbix or CBDT by swash's own rule ([`reads_as_sbix`]: an
//! `sbix` entry in the table directory, or `CBLC` and `CBDT` at one
//! offset), so swash never decodes a table KUI did not read. When that
//! rule says sbix and KUI cannot read the `sbix` table (one past the file,
//! a face with no `maxp`, or `CBLC` and `CBDT` at one offset and no
//! `sbix`), every glyph of the face fails, counted, outline-only glyphs
//! included, and CBDT is never read in its place. A face whose only colour
//! table is an `sbix` entry past the file is not a bitmap face at all
//! ([`ColorClass::None`]): its outlines draw.
//!
//! **The limit until F-772's second part.** swash locates and decodes CBDT
//! images, and its reads of them are not bounded here: a PNG's declared
//! size is allocated before KUI's check, a 16-bit PNG panics, a raw bitmap
//! of no width in a 1, 2 or 4-bit strike (formats 1, 6) panics, and its
//! sizes wrap in u32. Faces a library loads only through its gates (no
//! user-installed face, no third-party colour font) until then.

use swash::FontRef;
use swash::tag_from_bytes;

use crate::color_png::PngHeader;

/// What colour a face's glyphs can draw in, as the rasterizer tries it
/// (colour outlines first, as swash does).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ColorClass {
    /// Outlines only: coverage.
    #[default]
    None,
    /// Colour bitmaps (sbix, or CBDT and CBLC) and no colour outlines.
    Bitmap,
    /// Colour outlines (COLR, with the CPAL palette swash draws them in).
    Outline,
}

impl ColorClass {
    /// `face`'s class, from its tables.
    pub(crate) fn of(face: &FontRef<'_>) -> Self {
        let has = |tag: &[u8; 4]| face.table(tag_from_bytes(tag)).is_some();
        if has(b"COLR") && has(b"CPAL") {
            Self::Outline
        } else if has(b"sbix") || (has(b"CBDT") && has(b"CBLC")) {
            Self::Bitmap
        } else {
            Self::None
        }
    }
}

/// The longest side, in pixels, of a strike image KUI decodes or a box it
/// draws: 4 MiB of RGBA. Apple Color Emoji's largest strike is 160 px; a
/// box past this is past the glyph heap's default size anyway.
pub(crate) const MAX_SIDE: u32 = 1024;

/// The family whose images are centre-anchored ([`Anchor::Centre`]).
pub(crate) const APPLE_COLOR_EMOJI: &str = "Apple Color Emoji";

/// k: an Apple Color Emoji image's side, in ems of the font size. 1 for
/// now, which centres a 1 em image where CoreText centres its 1.25 em one
/// (CoreText's size waits for its advance to come with it).
pub(crate) const APPLE_EMOJI_SIDE_EM: f32 = 1.0;

/// How far above the baseline an Apple Color Emoji image's centre sits,
/// in ems: CoreText's at 13 pt (top 1.0 em above, bottom 0.25 em below).
pub(crate) const APPLE_EMOJI_CENTRE_EM: f32 = 0.375;

/// How a bitmap image is placed against the pen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Anchor {
    /// Centred half the advance after the pen and `centre_em` above the
    /// baseline; an image the strike's size is `round(side_em × size)`
    /// px a side ([`Anchor::drawn_side`]).
    Centre { side_em: f32, centre_em: f32 },
    /// By the record's origin offsets: its bottom-left corner, in strike
    /// pixels, from the pen on the baseline (y up).
    Origin,
}

impl Anchor {
    /// Apple Color Emoji's, with k = `side_em`.
    pub(crate) const fn apple(side_em: f32) -> Self {
        Self::Centre {
            side_em,
            centre_em: APPLE_EMOJI_CENTRE_EM,
        }
    }

    /// The image side the strike is chosen for at `size` px:
    /// `round(k × size)`, k = 1 for [`Self::Origin`].
    pub(crate) fn drawn_side(self, size: f32) -> u32 {
        let k = match self {
            Self::Centre { side_em, .. } => side_em,
            Self::Origin => 1.0,
        };
        (k * size).round().max(1.0) as u32
    }
}

/// The index of the strike to draw a glyph from, over `strikes` (each one's
/// index and ppem, any order) that hold it: the smallest at or above
/// `side`, else the largest. `None` when none holds it.
pub(crate) fn choose_strike(
    strikes: impl IntoIterator<Item = (usize, u16)>,
    side: u32,
) -> Option<usize> {
    let mut above: Option<(usize, u16)> = None;
    let mut largest: Option<(usize, u16)> = None;
    for (index, ppem) in strikes {
        if u32::from(ppem) >= side && above.is_none_or(|(_, held)| ppem < held) {
            above = Some((index, ppem));
        }
        if largest.is_none_or(|(_, held)| ppem > held) {
            largest = Some((index, ppem));
        }
    }
    above.or(largest).map(|(index, _)| index)
}

/// The box an image of `image` pixels from a strike of `ppem` covers at
/// `size` px, as `[left, top, right, bottom]` from the glyph's whole-pixel
/// pen on the baseline (x right, y down, max exclusive): the top-left
/// corner and the size each rounded, never truncated. `advance` is the
/// glyph's advance at `size` px; `origin` the record's offsets in strike
/// pixels (y up), which [`Anchor::Centre`] ignores. A centre-anchored image
/// the strike's size on a side is [`Anchor::drawn_side`] on that side.
pub(crate) fn place(
    anchor: Anchor,
    size: f32,
    advance: f32,
    ppem: u16,
    image: [u32; 2],
    origin: [i16; 2],
) -> [i32; 4] {
    let ppem = f32::from(ppem.max(1));
    let [w, h] = image.map(|v| v as f32);
    match anchor {
        Anchor::Centre { centre_em, .. } => {
            // Multiplied before it is divided, so a side of `ppem` pixels
            // is exactly the drawn side, whatever `size / ppem` rounds to.
            let drawn = anchor.drawn_side(size) as f32;
            let [dw, dh] = [w, h].map(|v| (v * drawn / ppem).round().max(1.0));
            let left = (advance / 2.0 - dw / 2.0).round();
            let top = (-centre_em * size - dh / 2.0).round();
            [left, top, left + dw, top + dh].map(|v| v as i32)
        }
        Anchor::Origin => {
            let scale = size / ppem;
            let [ox, oy] = origin.map(f32::from);
            let left = (ox * scale).round();
            let top = (-(oy + h) * scale).round();
            let [dw, dh] = [w, h].map(|v| (v * scale).round().max(1.0));
            [left, top, left + dw, top + dh].map(|v| v as i32)
        }
    }
}

/// `bounds`' width and height when neither is past [`MAX_SIDE`]: a box KUI
/// draws. `None` for a larger one, a counted failure.
pub(crate) fn drawable(bounds: [i32; 4]) -> Option<[u32; 2]> {
    let [left, top, right, bottom] = bounds.map(i64::from);
    let side = |from: i64, to: i64| {
        u32::try_from(to - from)
            .ok()
            .filter(|v| (1..=MAX_SIDE).contains(v))
    };
    Some([side(left, right)?, side(top, bottom)?])
}

/// What one sbix strike holds for a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    /// A PNG of this size (from its header), its bytes at `body` in the
    /// table (start, end).
    Png { size: [u32; 2], body: [usize; 2] },
    /// The image of the glyph named.
    Dupe(u16),
    /// The image of the glyph named, mirrored left to right.
    Flip(u16),
    /// A graphic type KUI does not read, or a PNG whose header
    /// [`PngHeader::read`] refuses: too short, of no pixels or past
    /// [`MAX_SIDE`] on a side, or naming what the PNG spec does not.
    Other,
}

/// A glyph's image in one strike, its record followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// The glyph whose PNG is drawn.
    pub(crate) image_glyph: u16,
    /// Mirrored left to right (a `flip` record).
    pub(crate) flip: bool,
    /// The PNG's width and height, strike pixels.
    pub(crate) size: [u32; 2],
    /// The origin offsets it is placed by, strike pixels (y up): the
    /// glyph's own record's, a `dupe`'s target's.
    pub(crate) origin: [i16; 2],
    /// Where the PNG's bytes are in the table (start, end): the image
    /// glyph's record's.
    pub(crate) png: [usize; 2],
}

/// Whether swash reads `face`'s colour bitmaps as sbix: its table
/// directory has an `sbix` entry ([`sbix_offset`] is not 0), or, with
/// none, `CBLC` and `CBDT` start at one offset (swash reads that offset as
/// an sbix table). Otherwise swash reads CBLC and CBDT. KUI picks by the
/// same rule, so the two never read different tables: an sbix entry past
/// the file is sbix to both, and fails; one at offset 0 is none to both.
pub(crate) fn reads_as_sbix(face: &FontRef<'_>) -> bool {
    let cblc = table_offset(face, b"CBLC");
    sbix_offset(face) != 0 || (cblc != 0 && cblc == table_offset(face, b"CBDT"))
}

/// Where `face`'s table directory says its `sbix` table starts, 0 for
/// none ([`table_offset`]).
pub(crate) fn sbix_offset(face: &FontRef<'_>) -> u32 {
    table_offset(face, b"sbix")
}

/// Where `face`'s table directory says its table `tag` starts, 0 for none:
/// swash's own reading (`table_offset`), a binary search of the directory
/// that leaves the table's length unchecked against the file (an entry
/// whose offset and length overflow `u32` is none).
pub(crate) fn table_offset(face: &FontRef<'_>, tag: &[u8; 4]) -> u32 {
    let directory = |face: &FontRef<'_>| -> Option<u32> {
        let base = face.offset as usize;
        let tag = u32::from_be_bytes(*tag);
        let (mut low, mut high) = (0, usize::from(u16_at(face.data, base.checked_add(4)?)?));
        while low < high {
            let middle = (low + high) / 2;
            let record = base.checked_add(12)?.checked_add(middle.checked_mul(16)?)?;
            match tag.cmp(&u32_at(face.data, record)?) {
                std::cmp::Ordering::Less => high = middle,
                std::cmp::Ordering::Greater => low = middle + 1,
                std::cmp::Ordering::Equal => {
                    let start = u32_at(face.data, record + 8)?;
                    start.checked_add(u32_at(face.data, record + 12)?)?;
                    return Some(start);
                }
            }
        }
        None
    };
    directory(face).unwrap_or(0)
}

/// A face's sbix table, read raw.
#[derive(Clone, Copy)]
pub(crate) struct Sbix<'a> {
    table: &'a [u8],
    glyphs: u16,
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

impl<'a> Sbix<'a> {
    /// `face`'s sbix table, with its glyph count from `maxp`.
    pub(crate) fn of(face: &FontRef<'a>) -> Option<Self> {
        let table = face.table(tag_from_bytes(b"sbix"))?;
        let glyphs = u16_at(face.table(tag_from_bytes(b"maxp"))?, 4)?;
        Some(Self { table, glyphs })
    }

    /// The face's glyph count (`maxp`).
    #[cfg(test)]
    pub(crate) const fn glyph_count(&self) -> u16 {
        self.glyphs
    }

    /// How many strikes it has: its count, clamped to the offsets the
    /// table has room for.
    pub(crate) fn strike_count(&self) -> usize {
        let room = self.table.len().saturating_sub(8) / 4;
        u32_at(self.table, 4).map_or(0, |n| (n as usize).min(room))
    }

    /// Strike `index`'s ppem and its offset in the table.
    pub(crate) fn strike(&self, index: usize) -> Option<(u16, usize)> {
        let at = index.checked_mul(4)?.checked_add(8)?;
        let offset = u32_at(self.table, at)? as usize;
        Some((u16_at(self.table, offset)?, offset))
    }

    /// The record strike `strike` (an offset from [`Self::strike`]) holds
    /// for `glyph`, with its origin offsets; `None` when it holds none.
    pub(crate) fn record(&self, strike: usize, glyph: u16) -> Option<([i16; 2], Record)> {
        if glyph >= self.glyphs {
            return None;
        }
        let at = strike.checked_add(4 + usize::from(glyph) * 4)?;
        let (start, end) = (
            u32_at(self.table, at)?,
            u32_at(self.table, at.checked_add(4)?)?,
        );
        if end <= start {
            return None;
        }
        let (from, to) = (
            strike.checked_add(start as usize)?,
            strike.checked_add(end as usize)?,
        );
        let data = self.table.get(from..to)?;
        let origin = [u16_at(data, 0)? as i16, u16_at(data, 2)? as i16];
        let body = data.get(8..).unwrap_or(&[]);
        let record = match data.get(4..8)? {
            b"png " => PngHeader::read(body).map_or(Record::Other, |header| Record::Png {
                size: header.size,
                // `data` is 8 bytes or more: it holds the record header.
                body: [from + 8, to],
            }),
            b"dupe" => u16_at(body, 0).map_or(Record::Other, Record::Dupe),
            b"flip" => u16_at(body, 0).map_or(Record::Other, Record::Flip),
            _ => Record::Other,
        };
        Some((origin, record))
    }

    /// `glyph`'s image in strike `strike`, followed one level: `Ok(None)`
    /// when the strike holds no record for it, `Err` when the record is not
    /// one KUI draws (another graphic type, or a `dupe` or `flip` naming
    /// anything but a PNG).
    pub(crate) fn resolve(&self, strike: usize, glyph: u16) -> Result<Option<Resolved>, ()> {
        let Some((origin, record)) = self.record(strike, glyph) else {
            return Ok(None);
        };
        let (image_glyph, flip) = match record {
            Record::Png { size, body } => {
                return Ok(Some(Resolved {
                    image_glyph: glyph,
                    flip: false,
                    size,
                    origin,
                    png: body,
                }));
            }
            Record::Dupe(named) => (named, false),
            Record::Flip(named) => (named, true),
            Record::Other => return Err(()),
        };
        match self.record(strike, image_glyph) {
            Some((target, Record::Png { size, body })) => Ok(Some(Resolved {
                image_glyph,
                flip,
                size,
                origin: if flip { origin } else { target },
                png: body,
            })),
            _ => Err(()),
        }
    }

    /// The bytes of the PNG `resolved` names in this table.
    pub(crate) fn png(&self, resolved: &Resolved) -> Option<&'a [u8]> {
        let [start, end] = resolved.png;
        self.table.get(start..end)
    }
}

/// What a CBDT strike holds for a glyph, as its CBLC index subtable says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CbdtImage {
    /// A PNG (image formats 17-19) in a 32-bit strike: colour.
    Png,
    /// A raw bitmap (formats 1, 2, 6, 7, and 5 with its size checked) in
    /// a 1, 2, 4 or 8-bit strike: coverage.
    Coverage,
    /// What KUI does not hand swash: a raw 32-bit bitmap (premultiplied
    /// BGRA, which swash reads as straight RGBA or overruns), a PNG in a
    /// coverage strike, a composite, another bit depth, a format 5 bitmap
    /// whose index subtable's size is not its bitmap's (swash's decode
    /// panics on it), or an index subtable of format 4 (swash's search of
    /// it does not end), of format 5 (swash reads none) or unknown.
    Other,
}

/// A face's CBLC table (its CBDT beside it), read raw: the strikes, and
/// which index subtable holds a glyph. swash finds the glyph's data and
/// decodes it; KUI reads only the headers that say whether it may.
#[derive(Clone, Copy)]
pub(crate) struct Cblc<'a> {
    table: &'a [u8],
}

impl<'a> Cblc<'a> {
    /// `face`'s CBLC table, when it has CBDT beside it.
    pub(crate) fn of(face: &FontRef<'a>) -> Option<Self> {
        face.table(tag_from_bytes(b"CBDT"))?;
        Some(Self {
            table: face.table(tag_from_bytes(b"CBLC"))?,
        })
    }

    /// How many strikes it has: its count, clamped to the 48-byte size
    /// records the table has room for.
    pub(crate) fn strike_count(&self) -> usize {
        let room = self.table.len().saturating_sub(8) / 48;
        u32_at(self.table, 4).map_or(0, |n| (n as usize).min(room))
    }

    /// Strike `index`'s size record; `None` past [`Self::strike_count`].
    fn size_record(&self, index: usize) -> Option<&'a [u8]> {
        if index >= self.strike_count() {
            return None;
        }
        let at = index.checked_mul(48)?.checked_add(8)?;
        self.table.get(at..at.checked_add(48)?)
    }

    /// Strike `index`'s ppem (y, as swash reads it) and bit depth.
    pub(crate) fn strike(&self, index: usize) -> Option<(u16, u8)> {
        let record = self.size_record(index)?;
        Some((u16::from(record[45]), record[46]))
    }

    /// The subtable array entries one glyph's search may read across all
    /// its strikes ([`Self::image`]): one walk of the table. Strikes whose
    /// arrays are their own never need more; strikes that share one array
    /// would otherwise cost the strikes times its entries.
    pub(crate) fn walk_budget(&self) -> usize {
        self.table.len() / 8
    }

    /// What strike `index` holds for `glyph`, from the first index
    /// subtable whose range holds it (the one swash reads); `None` when
    /// none does, or when `budget` ([`Self::walk_budget`], spent one
    /// array entry at a time) runs out first.
    pub(crate) fn image(&self, index: usize, glyph: u16, budget: &mut usize) -> Option<CbdtImage> {
        let record = self.size_record(index)?;
        if glyph < u16_at(record, 40)? || glyph > u16_at(record, 42)? {
            return None;
        }
        let array = u32_at(record, 0)? as usize;
        let room = self.table.len().saturating_sub(array) / 8;
        let count = (u32_at(record, 8)? as usize).min(room);
        for entry in 0..count {
            *budget = budget.checked_sub(1)?;
            let at = array.checked_add(entry * 8)?;
            if glyph < u16_at(self.table, at)? {
                return None;
            }
            if glyph > u16_at(self.table, at + 2)? {
                continue;
            }
            let header = array.checked_add(u32_at(self.table, at + 4)? as usize)?;
            let index_format = u16_at(self.table, header)?;
            let image_format = u16_at(self.table, header.checked_add(2)?)?;
            let depth = record[46];
            return Some(match (index_format, depth, image_format) {
                (1..=3, 32, 17..=19) => CbdtImage::Png,
                (1..=3, 1 | 2 | 4 | 8, 1 | 2 | 6 | 7) => CbdtImage::Coverage,
                // Format 5 has no size of its own: swash reads the index
                // subtable's, and its decode panics unless that is the
                // bitmap's (w × h × depth bits, whole bytes).
                (2, 1 | 2 | 4 | 8, 5) if self.sized_bitmap(header, depth) => CbdtImage::Coverage,
                _ => CbdtImage::Other,
            });
        }
        None
    }

    /// Whether the index subtable of format 2 at `header` gives its
    /// bitmaps (`depth` bits a pixel, bit-aligned) the size their metrics
    /// need: its image size, then big metrics (height, width).
    fn sized_bitmap(&self, header: usize, depth: u8) -> bool {
        let read = || {
            let size = u32_at(self.table, header.checked_add(8)?)?;
            let height = *self.table.get(header.checked_add(12)?)?;
            let width = *self.table.get(header.checked_add(13)?)?;
            Some((
                size,
                u64::from(width) * u64::from(height) * u64::from(depth),
            ))
        };
        read().is_some_and(|(size, bits)| u64::from(size) == bits.div_ceil(8))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_strike_is_the_smallest_at_or_above_the_side_else_the_largest() {
        // Apple Color Emoji's ppems, stored in no particular order here.
        let strikes = [(0, 64), (1, 20), (2, 160), (3, 26), (4, 32), (5, 40)];
        assert_eq!(choose_strike(strikes, 26), Some(3), "exactly 26");
        assert_eq!(choose_strike(strikes, 27), Some(4), "26.5 rounds to 27: 32");
        assert_eq!(choose_strike(strikes, 13), Some(1), "below the smallest");
        assert_eq!(choose_strike(strikes, 192), Some(2), "past the largest");
        // Only strikes that hold the glyph are offered.
        assert_eq!(choose_strike([(0, 64), (2, 160)], 27), Some(0));
        assert_eq!(choose_strike(std::iter::empty(), 27), None);
    }

    #[test]
    fn the_drawn_side_rounds_k_times_the_size() {
        assert_eq!(Anchor::apple(1.0).drawn_side(26.5), 27);
        assert_eq!(Anchor::apple(1.0).drawn_side(26.4), 26);
        assert_eq!(Anchor::apple(1.25).drawn_side(26.0), 33);
        assert_eq!(Anchor::Origin.drawn_side(12.6), 13);
    }

    /// Apple Color Emoji at 13 px, k = 1, a 1 em advance: a 13 px square
    /// centred 6.5 px after the pen and 4.875 px above the baseline, top
    /// rounded to -11, its bottom 2 px (0.125 em, rounded) below.
    #[test]
    fn apple_s_image_is_centre_anchored() {
        let apple = Anchor::apple(1.0);
        assert_eq!(
            place(apple, 13.0, 13.0, 20, [20, 20], [0, 0]),
            [0, -11, 13, 2]
        );
        // 26 px from the 26 strike: [0, -23, 26, 3], the centre 9.75 px up.
        assert_eq!(
            place(apple, 26.0, 26.0, 26, [26, 26], [0, 0]),
            [0, -23, 26, 3]
        );
        // k = 1.25 at 13 px: 16 px, centred on the same point.
        assert_eq!(
            place(Anchor::apple(1.25), 13.0, 13.0, 20, [20, 20], [0, 0]),
            [-2, -13, 14, 3]
        );
    }

    /// Rounded, never truncated: 9.6 px of image is 10, an offset of 4.7
    /// px is 5; the origin offsets are 16-bit (300 strike px).
    #[test]
    fn origin_placement_rounds_and_reads_16_bit_offsets() {
        // A 32 ppem strike at 30 px: scale 0.9375.
        let [left, top, right, bottom] = place(Anchor::Origin, 30.0, 30.0, 32, [32, 31], [5, -6]);
        assert_eq!(
            (left, right - left),
            (5, 30),
            "5 × 0.9375 = 4.69, 32 × 0.9375 = 30"
        );
        assert_eq!(
            (top, bottom - top),
            (-23, 29),
            "-(-6 + 31) × 0.9375 = -23.4; 31 × 0.9375 = 29.06"
        );
        let far = place(Anchor::Origin, 32.0, 32.0, 32, [8, 8], [300, 0]);
        assert_eq!(far[0], 300, "an offset past 8 bits");
    }

    /// The glyphs [`table`] has records for; glyph `TABLE_GLYPHS` is past
    /// `maxp`.
    pub(crate) const TABLE_GLYPHS: u16 = 7;

    /// A PNG's signature and header: `w` by `h`, `depth` bits a channel,
    /// RGBA.
    pub(crate) fn png_header(w: u32, h: u32, depth: u8) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&[depth, 6, 0, 0, 0]);
        bytes
    }

    /// An sbix record: origin offsets, graphic type, body.
    pub(crate) fn record(origin: [i16; 2], tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&origin[0].to_be_bytes());
        bytes.extend_from_slice(&origin[1].to_be_bytes());
        bytes.extend_from_slice(tag);
        bytes.extend_from_slice(body);
        bytes
    }

    /// An sbix table of one 20 ppem strike over `records`, one a glyph.
    pub(crate) fn table_of(records: &[Vec<u8>]) -> Vec<u8> {
        let mut strike = Vec::new();
        strike.extend_from_slice(&20u16.to_be_bytes());
        strike.extend_from_slice(&72u16.to_be_bytes());
        let mut at = 4 + 4 * (records.len() as u32 + 1);
        for record in records {
            strike.extend_from_slice(&at.to_be_bytes());
            at += record.len() as u32;
        }
        strike.extend_from_slice(&at.to_be_bytes());
        for record in records {
            strike.extend_from_slice(record);
        }
        let mut sbix = Vec::new();
        sbix.extend_from_slice(&1u16.to_be_bytes());
        sbix.extend_from_slice(&1u16.to_be_bytes());
        sbix.extend_from_slice(&1u32.to_be_bytes());
        sbix.extend_from_slice(&12u32.to_be_bytes());
        sbix.extend_from_slice(&strike);
        sbix
    }

    /// An sbix table of one 20 ppem strike over [`TABLE_GLYPHS`] glyphs:
    /// 0 has no record, 1 a PNG of 18 × 19 at (300, -4), 2 a `flip` of 1,
    /// 3 a `dupe` of 2 (a second level), 4 a `dupe` of 1 with its own
    /// origin (5, 5), 5 a 16-bit PNG, 6 a `jpg `.
    pub(crate) fn table() -> Vec<u8> {
        table_of(&[
            Vec::new(),
            record([300, -4], b"png ", &png_header(18, 19, 8)),
            record([0, 0], b"flip", &1u16.to_be_bytes()),
            record([0, 0], b"dupe", &2u16.to_be_bytes()),
            record([5, 5], b"dupe", &1u16.to_be_bytes()),
            record([0, 0], b"png ", &png_header(4, 4, 16)),
            record([0, 0], b"jpg ", &[0xff, 0xd8, 0xff]),
        ])
    }

    pub(crate) fn sbix(bytes: &[u8]) -> Sbix<'_> {
        Sbix {
            table: bytes,
            glyphs: TABLE_GLYPHS,
        }
    }

    #[test]
    fn the_reader_follows_one_level_and_reads_the_png_header() {
        let bytes = table();
        let sbix = sbix(&bytes);
        assert_eq!(sbix.strike_count(), 1);
        let (ppem, strike) = sbix.strike(0).expect("a strike");
        assert_eq!(ppem, 20);
        assert_eq!(sbix.resolve(strike, 0), Ok(None), "no record");
        let first = sbix.resolve(strike, 1).ok().flatten().expect("a PNG");
        assert_eq!(
            sbix.png(&first),
            Some(&png_header(18, 19, 8)[..]),
            "the record's body, its PNG"
        );
        let png = Resolved {
            image_glyph: 1,
            flip: false,
            size: [18, 19],
            origin: [300, -4],
            png: first.png,
        };
        assert_eq!(sbix.resolve(strike, 1), Ok(Some(png)), "16-bit offsets");
        assert_eq!(
            sbix.resolve(strike, 2),
            Ok(Some(Resolved {
                flip: true,
                origin: [0, 0],
                ..png
            })),
            "a flip of a PNG, placed by its own origin"
        );
        assert_eq!(
            sbix.resolve(strike, 3),
            Err(()),
            "a dupe of a flip: two levels"
        );
        assert_eq!(
            sbix.resolve(strike, 4),
            Ok(Some(png)),
            "a dupe, placed by its target's origin, not its own (5, 5)"
        );
        assert_eq!(
            sbix.resolve(strike, 5)
                .map(|found| found.map(|found| found.size)),
            Ok(Some([4, 4])),
            "16 bits a channel, as the PNG spec allows"
        );
        assert_eq!(
            sbix.resolve(strike, 6),
            Err(()),
            "a graphic type KUI does not read"
        );
        assert_eq!(sbix.resolve(strike, TABLE_GLYPHS), Ok(None), "past maxp");
    }

    /// Every prefix of the table reads without a panic, and finds nothing
    /// the whole table does not: a truncated table is a smaller one.
    #[test]
    fn a_truncated_table_reads_without_a_panic() {
        let bytes = table();
        let whole = sbix(&bytes);
        let (_, strike) = whole.strike(0).expect("a strike");
        for len in 0..=bytes.len() {
            let cut = sbix(&bytes[..len]);
            let _ = cut.strike_count();
            for glyph in 0..=TABLE_GLYPHS {
                if let Ok(Some(found)) = cut.resolve(strike, glyph) {
                    assert_eq!(whole.resolve(strike, glyph), Ok(Some(found)), "{len}");
                }
                let _ = cut.strike(usize::from(glyph));
            }
        }
    }

    /// Records too short for what they name are records KUI does not
    /// draw: a PNG under its signature and header's 29 bytes (28 is one
    /// short), a `dupe` or `flip` without its glyph; one under the 8-byte
    /// record header is none.
    #[test]
    fn a_short_record_is_one_kui_does_not_draw() {
        let full = png_header(4, 4, 8);
        let bytes = table_of(&[
            record([0, 0], b"png ", &full[..28]),
            record([0, 0], b"png ", &full[..16]),
            record([0, 0], b"dupe", &[0]),
            record([0, 0], b"flip", &[]),
            vec![0; 7],
        ]);
        let sbix = Sbix {
            table: &bytes,
            glyphs: 5,
        };
        let (_, strike) = sbix.strike(0).expect("a strike");
        for glyph in 0..4 {
            assert_eq!(sbix.resolve(strike, glyph), Err(()), "glyph {glyph}");
        }
        assert_eq!(sbix.record(strike, 4), None, "under the record header");
    }

    /// The header's height is bounded as its width is.
    #[test]
    fn a_png_is_bounded_by_its_height_too() {
        for (height, drawn) in [(MAX_SIDE, true), (MAX_SIDE + 1, false), (0, false)] {
            let bytes = table_of(&[record([0, 0], b"png ", &png_header(4, height, 8))]);
            let sbix = Sbix {
                table: &bytes,
                glyphs: 1,
            };
            let (_, strike) = sbix.strike(0).expect("a strike");
            assert_eq!(sbix.resolve(strike, 0).is_ok(), drawn, "{height} px high");
        }
    }

    /// One CBLC strike: ppem, bit depth, and its index subtables, each
    /// `(first, last, index format, image format)`.
    pub(crate) type CblcStrike<'a> = (u8, u8, &'a [(u16, u16, u16, u16)]);

    /// A CBLC table of `strikes`, the subtable arrays after the size
    /// records.
    pub(crate) fn cblc_of(strikes: &[CblcStrike<'_>]) -> Vec<u8> {
        let mut table = Vec::new();
        table.extend_from_slice(&3u16.to_be_bytes());
        table.extend_from_slice(&0u16.to_be_bytes());
        table.extend_from_slice(&(strikes.len() as u32).to_be_bytes());
        let mut arrays = Vec::new();
        let mut at = 8 + 48 * strikes.len();
        for &(ppem, depth, subtables) in strikes {
            let start = subtables.iter().map(|s| s.0).min().unwrap_or(0);
            let end = subtables.iter().map(|s| s.1).max().unwrap_or(0);
            table.extend_from_slice(&(at as u32).to_be_bytes());
            table.extend_from_slice(&0u32.to_be_bytes());
            table.extend_from_slice(&(subtables.len() as u32).to_be_bytes());
            table.extend_from_slice(&[0; 28]);
            table.extend_from_slice(&start.to_be_bytes());
            table.extend_from_slice(&end.to_be_bytes());
            table.extend_from_slice(&[ppem, ppem, depth, 1]);
            let mut array = Vec::new();
            let headers = 8 * subtables.len();
            for (n, &(first, last, _, _)) in subtables.iter().enumerate() {
                array.extend_from_slice(&first.to_be_bytes());
                array.extend_from_slice(&last.to_be_bytes());
                array.extend_from_slice(&((headers + 8 * n) as u32).to_be_bytes());
            }
            for &(_, _, index, image) in subtables {
                array.extend_from_slice(&index.to_be_bytes());
                array.extend_from_slice(&image.to_be_bytes());
                array.extend_from_slice(&0u32.to_be_bytes());
            }
            at += array.len();
            arrays.extend_from_slice(&array);
        }
        table.extend_from_slice(&arrays);
        table
    }

    /// KUI hands swash a PNG from a 32-bit strike and a raw bitmap from a
    /// 1-8-bit one; a raw 32-bit bitmap, a PNG in a coverage strike, a
    /// composite, another depth and an index subtable of format 4, 5 or of
    /// no known format are images KUI does not draw. The subtable read is
    /// the first whose range holds the glyph; a glyph outside the
    /// strike's range, or between subtables, has none.
    #[test]
    fn the_cblc_reader_names_what_kui_hands_swash() {
        let bytes = cblc_of(&[
            (
                109,
                32,
                &[
                    (1, 3, 1, 17),
                    (4, 4, 2, 18),
                    (5, 5, 3, 19),
                    (6, 6, 1, 1),
                    (7, 7, 1, 5),
                    (8, 8, 1, 6),
                    (9, 9, 4, 17),
                    (10, 10, 1, 8),
                    (12, 12, 6, 17),
                    (12, 13, 1, 17),
                ],
            ),
            (
                16,
                8,
                &[(1, 2, 3, 7), (3, 3, 1, 17), (4, 4, 1, 1), (5, 5, 5, 1)],
            ),
            (16, 4, &[(1, 1, 1, 2)]),
            (16, 16, &[(1, 1, 1, 1)]),
        ]);
        let cblc = Cblc { table: &bytes };
        assert_eq!(cblc.strike_count(), 4);
        assert_eq!(cblc.strike(0), Some((109, 32)));
        assert_eq!(cblc.strike(1), Some((16, 8)));
        assert_eq!(cblc.strike(4), None);
        let image = |strike: usize, glyph: u16| cblc.image(strike, glyph, &mut cblc.walk_budget());
        for glyph in [1, 2, 3, 4, 5, 13] {
            assert_eq!(image(0, glyph), Some(CbdtImage::Png), "glyph {glyph}");
        }
        for glyph in [6, 7, 8] {
            assert_eq!(
                image(0, glyph),
                Some(CbdtImage::Other),
                "raw 32-bit {glyph}"
            );
        }
        assert_eq!(image(0, 9), Some(CbdtImage::Other), "index format 4");
        assert_eq!(image(0, 10), Some(CbdtImage::Other), "a composite");
        assert_eq!(image(0, 11), None, "between subtables");
        assert_eq!(
            image(0, 12),
            Some(CbdtImage::Other),
            "the first subtable that holds it: format 6"
        );
        assert_eq!(image(0, 0), None, "before the strike's range");
        assert_eq!(image(0, 14), None, "past the strike's range");
        assert_eq!(image(1, 1), Some(CbdtImage::Coverage), "8-bit format 7");
        assert_eq!(
            image(1, 3),
            Some(CbdtImage::Other),
            "a PNG in a coverage strike"
        );
        assert_eq!(image(1, 4), Some(CbdtImage::Coverage));
        assert_eq!(image(1, 5), Some(CbdtImage::Other), "index format 5");
        assert_eq!(image(2, 1), Some(CbdtImage::Coverage), "4-bit format 2");
        assert_eq!(image(3, 1), Some(CbdtImage::Other), "16 bits");
    }

    /// An index subtable of format 2 over image format 5: drawn only when
    /// its image size is its bitmaps' (w × h × depth bits, whole bytes),
    /// short or long; swash's decode panics on any other.
    #[test]
    fn a_format_5_bitmap_is_drawn_only_at_its_size() {
        let format_2 = |depth: u8, size: Option<u32>, [w, h]: [u8; 2]| {
            let mut table = cblc_of(&[(20, depth, &[(1, 1, 2, 5)])]);
            if let Some(size) = size {
                table.extend_from_slice(&size.to_be_bytes());
                table.extend_from_slice(&[h, w, 0, 0, 0, 0, 0, 0]);
            }
            let cblc = Cblc { table: &table };
            cblc.image(0, 1, &mut cblc.walk_budget())
        };
        let (coverage, other) = (Some(CbdtImage::Coverage), Some(CbdtImage::Other));
        assert_eq!(format_2(8, Some(4), [2, 2]), coverage);
        assert_eq!(format_2(8, Some(3), [2, 2]), other, "short");
        assert_eq!(format_2(8, Some(5), [2, 2]), other, "long");
        assert_eq!(format_2(1, Some(2), [3, 3]), coverage, "9 bits: 2 bytes");
        assert_eq!(format_2(1, Some(1), [3, 3]), other);
        assert_eq!(format_2(4, Some(3), [5, 1]), coverage, "20 bits: 3 bytes");
        assert_eq!(format_2(8, None, [2, 2]), other, "no size to read");
    }

    /// Strikes that share one index array cost one walk of the table, not
    /// one a strike: the budget runs out on the third strike here, and a
    /// glyph search with none left finds nothing.
    #[test]
    fn strikes_sharing_an_array_cost_one_walk() {
        let entries: Vec<_> = (0..50).map(|n| (n, n, 1, 17)).collect();
        let one = cblc_of(&[(20, 32, &entries)]);
        let strikes = 3;
        let array = 8 + 48 * strikes;
        let mut bytes = one[..8].to_vec();
        bytes[4..8].copy_from_slice(&(strikes as u32).to_be_bytes());
        for _ in 0..strikes {
            let mut record = one[8..56].to_vec();
            record[0..4].copy_from_slice(&(array as u32).to_be_bytes());
            // A range past every subtable: each search walks all 50.
            record[42..44].copy_from_slice(&60u16.to_be_bytes());
            bytes.extend_from_slice(&record);
        }
        bytes.extend_from_slice(&one[56..]);
        let cblc = Cblc { table: &bytes };
        let mut budget = cblc.walk_budget();
        assert!(budget < 3 * 50, "{budget}");
        for strike in 0..strikes {
            assert_eq!(cblc.image(strike, 55, &mut budget), None);
        }
        assert_eq!(budget, 0, "the third strike's walk stops at the budget");
        assert_eq!(cblc.image(0, 49, &mut budget), None, "none left");
        assert_eq!(
            cblc.image(0, 49, &mut cblc.walk_budget()),
            Some(CbdtImage::Png)
        );
    }

    /// A malformed CBLC costs at most a walk of its own bytes: its counts
    /// are clamped to the room the table has, and every prefix reads
    /// without a panic and finds nothing the whole table does not.
    #[test]
    fn a_malformed_cblc_is_bounded() {
        let mut bytes = cblc_of(&[(20, 32, &[(1, 3, 1, 17), (4, 4, 1, 17)])]);
        bytes[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            Cblc { table: &bytes }.strike_count(),
            (bytes.len() - 8) / 48
        );
        // The subtable count runs to u32::MAX: the walk stops at the table.
        bytes[8 + 8..8 + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        let cblc = Cblc { table: &bytes };
        let image = |cblc: &Cblc<'_>, glyph| cblc.image(0, glyph, &mut cblc.walk_budget());
        assert_eq!(image(&cblc, 4), Some(CbdtImage::Png));
        assert_eq!(image(&cblc, 5), None);
        for len in 0..=bytes.len() {
            let cut = Cblc {
                table: &bytes[..len],
            };
            for glyph in 0..6 {
                if let Some(found) = image(&cut, glyph) {
                    assert_eq!(image(&cblc, glyph), Some(found), "{len}");
                }
            }
            let _ = (cut.strike_count(), cut.strike(0), cut.strike(usize::MAX));
        }
    }

    /// A centre-anchored image the strike's size on a side is the drawn
    /// side, `round(k × size)`, at every size from every strike: the
    /// strike is chosen for the side the box gets.
    #[test]
    fn a_centred_strike_sized_image_is_the_drawn_side() {
        for ppem in [20_u16, 26, 32, 40, 48, 52, 64, 96, 160] {
            for k in [1.0_f32, 1.25] {
                for step in 8 * 64..=200 * 64 {
                    let size = step as f32 / 64.0;
                    let anchor = Anchor::apple(k);
                    let edge = u32::from(ppem);
                    let [left, top, right, bottom] =
                        place(anchor, size, size, ppem, [edge, edge], [0, 0]);
                    let drawn = anchor.drawn_side(size) as i32;
                    assert_eq!(
                        (right - left, bottom - top),
                        (drawn, drawn),
                        "{ppem} ppem, k {k}, {size} px"
                    );
                }
            }
        }
    }

    /// A box is drawn up to `MAX_SIDE` on a side and refused past it, also
    /// when its edges are far apart (no overflow).
    #[test]
    fn a_box_is_drawable_up_to_the_largest_side() {
        let max = MAX_SIDE as i32;
        assert_eq!(drawable([0, -max, max, 0]), Some([MAX_SIDE; 2]));
        assert_eq!(drawable([0, 0, max + 1, 1]), None);
        assert_eq!(drawable([0, 0, 1, max + 1]), None);
        assert_eq!(drawable([i32::MIN, 0, i32::MAX, 1]), None);
        assert_eq!(drawable([1, 0, 0, 1]), None, "inside out");
        assert_eq!(drawable([0, 0, 0, 1]), None, "no width");
    }

    /// A malformed table costs at most a walk of its own bytes: the strike
    /// count is clamped to the offsets it has room for, an offset past the
    /// table or past `usize` reads nothing, and a PNG header past
    /// `MAX_SIDE` (or of no pixels) is a record KUI does not draw.
    #[test]
    fn a_malformed_table_is_bounded() {
        let mut bytes = table();
        bytes[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
        let sbix = sbix(&bytes);
        assert_eq!(sbix.strike_count(), (bytes.len() - 8) / 4);
        assert_eq!(sbix.strike(usize::MAX), None);
        assert_eq!(sbix.record(usize::MAX - 2, 1), None);
        // Glyph 1's record runs to u32::MAX.
        let (_, strike) = sbix.strike(0).expect("a strike");
        let mut long = bytes.clone();
        let end = strike + 4 + 2 * 4;
        long[end..end + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        let sbix = super::tests::sbix(&long);
        assert_eq!(sbix.record(strike, 1), None);
        // Glyph 1's PNG header: 18 x 19, then past the largest side, then 0.
        let ihdr = strike + 4 + (usize::from(TABLE_GLYPHS) + 1) * 4 + 8 + 16;
        assert_eq!(&bytes[ihdr..ihdr + 4], &18_u32.to_be_bytes());
        for (width, drawn) in [(MAX_SIDE, true), (MAX_SIDE + 1, false), (0, false)] {
            let mut sized = bytes.clone();
            sized[ihdr..ihdr + 4].copy_from_slice(&width.to_be_bytes());
            let sbix = super::tests::sbix(&sized);
            assert_eq!(
                sbix.resolve(strike, 1).is_ok(),
                drawn,
                "a PNG {width} px wide"
            );
        }
    }
}
