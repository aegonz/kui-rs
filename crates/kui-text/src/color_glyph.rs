//! Colour bitmap glyphs (sbix, CBDT): which strike draws a glyph, what an
//! sbix record holds, and where the image goes (1.13b B3).
//!
//! swash decodes the PNGs, at the strike's own size so it never resizes;
//! KUI does the rest, for swash's sbix path truncates sizes, cuts origin
//! offsets to 8 bits, reads no `flip` record (108 Apple Color Emoji glyphs
//! a strike) and resizes on straight alpha with a ringing filter:
//!
//! - **The strike** ([`choose_strike`]): the smallest that holds the glyph
//!   at or above the drawn side, `round(k × size)`, so 26.5 px picks 32,
//!   not 26; else the largest that holds it. Strikes hold different glyph
//!   sets, so each is asked.
//! - **The record** ([`Sbix::resolve`]): `png `, or `dupe` and `flip`
//!   naming a `png ` glyph one level deep (`flip` mirrors it); anything
//!   else fails, counted ([`crate::RasterError::ColorFailed`]). The PNG's
//!   size comes from its own header; the origin offsets are 16 bits.
//! - **The box** ([`place`]): one function for the raster and for the ink
//!   box, rounded, never truncated. Apple Color Emoji's images (origin
//!   offsets 0) are centre-anchored as CoreText draws them (C1): side
//!   `round(k × size)`, centre x half the advance after the pen, centre y
//!   0.375 em above the baseline, top-left on a whole pixel. Other faces
//!   use their origin offsets with k = 1.

use swash::FontRef;
use swash::tag_from_bytes;

/// What colour a face's glyphs can draw in, as the rasterizer tries it
/// (colour outlines first, as swash does).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ColorClass {
    /// Outlines only: coverage.
    #[default]
    None,
    /// Colour bitmaps (sbix, or CBDT and CBLC) and no colour outlines.
    Bitmap,
    /// Colour outlines (COLR).
    Outline,
}

impl ColorClass {
    /// `face`'s class, from its tables.
    pub(crate) fn of(face: &FontRef<'_>) -> Self {
        let has = |tag: &[u8; 4]| face.table(tag_from_bytes(tag)).is_some();
        if has(b"COLR") {
            Self::Outline
        } else if has(b"sbix") || (has(b"CBDT") && has(b"CBLC")) {
            Self::Bitmap
        } else {
            Self::None
        }
    }
}

/// The family whose images are centre-anchored ([`Anchor::Centre`]).
pub(crate) const APPLE_COLOR_EMOJI: &str = "Apple Color Emoji";

/// k: an Apple Color Emoji image's side, in ems of the font size. 1 in
/// B3, which centres a 1 em image where CoreText centres its 1.25 em one;
/// B4 sets 1.25 with CoreText's advance.
pub(crate) const APPLE_EMOJI_SIDE_EM: f32 = 1.0;

/// How far above the baseline an Apple Color Emoji image's centre sits,
/// in ems: CoreText's at 13 pt (top 1.0 em above, bottom 0.25 em below).
pub(crate) const APPLE_EMOJI_CENTRE_EM: f32 = 0.375;

/// How a bitmap image is placed against the pen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Anchor {
    /// Centred half the advance after the pen and `centre_em` above the
    /// baseline, `side_em` ems on its longer side.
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
/// pen on the baseline (x right, y down, max exclusive): every edge
/// rounded. `advance` is the glyph's advance at `size` px; `origin` the
/// record's offsets in strike pixels (y up), which [`Anchor::Centre`]
/// ignores.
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
        Anchor::Centre { side_em, centre_em } => {
            let scale = side_em * size / ppem;
            let [dw, dh] = [w, h].map(|v| (v * scale).round().max(1.0));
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

/// What one sbix strike holds for a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    /// A PNG of this size (from its header).
    Png { size: [u32; 2] },
    /// The image of the glyph named.
    Dupe(u16),
    /// The image of the glyph named, mirrored left to right.
    Flip(u16),
    /// A graphic type KUI does not read (or a PNG too short for its
    /// header).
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
    /// The glyph's own record's origin offsets, strike pixels (y up).
    pub(crate) origin: [i16; 2],
}

/// A face's sbix table, read raw.
#[derive(Clone, Copy)]
pub(crate) struct Sbix<'a> {
    table: &'a [u8],
    glyphs: u16,
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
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

    /// How many strikes it has.
    pub(crate) fn strike_count(&self) -> usize {
        u32_at(self.table, 4).map_or(0, |n| n as usize)
    }

    /// Strike `index`'s ppem and its offset in the table.
    pub(crate) fn strike(&self, index: usize) -> Option<(u16, usize)> {
        let offset = u32_at(self.table, 8 + index * 4)? as usize;
        Some((u16_at(self.table, offset)?, offset))
    }

    /// The record strike `strike` (an offset from [`Self::strike`]) holds
    /// for `glyph`, with its origin offsets; `None` when it holds none.
    pub(crate) fn record(&self, strike: usize, glyph: u16) -> Option<([i16; 2], Record)> {
        if glyph >= self.glyphs {
            return None;
        }
        let at = strike + 4 + usize::from(glyph) * 4;
        let (start, end) = (u32_at(self.table, at)?, u32_at(self.table, at + 4)?);
        if end <= start {
            return None;
        }
        let data = self
            .table
            .get(strike + start as usize..strike + end as usize)?;
        let origin = [u16_at(data, 0)? as i16, u16_at(data, 2)? as i16];
        let body = data.get(8..).unwrap_or(&[]);
        let record = match data.get(4..8)? {
            b"png " => match (u32_at(body, 16), u32_at(body, 20)) {
                (Some(w), Some(h)) if w > 0 && h > 0 => Record::Png { size: [w, h] },
                _ => Record::Other,
            },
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
            Record::Png { size } => {
                return Ok(Some(Resolved {
                    image_glyph: glyph,
                    flip: false,
                    size,
                    origin,
                }));
            }
            Record::Dupe(named) => (named, false),
            Record::Flip(named) => (named, true),
            Record::Other => return Err(()),
        };
        match self.record(strike, image_glyph) {
            Some((_, Record::Png { size })) => Ok(Some(Resolved {
                image_glyph,
                flip,
                size,
                origin,
            })),
            _ => Err(()),
        }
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
        // k = 1.25 (B4's) at 13 px: 16 px, centred on the same point.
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

    /// An sbix table of one 20 ppem strike over four glyphs: 0 has no
    /// record, 1 a PNG of 18 × 19 at (300, -4), 2 a `flip` of 1, 3 a
    /// `dupe` of 2 (a second level), and a fifth glyph past `maxp`.
    pub(crate) fn table() -> Vec<u8> {
        let png = |w: u32, h: u32| {
            let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            bytes.extend_from_slice(&w.to_be_bytes());
            bytes.extend_from_slice(&h.to_be_bytes());
            bytes
        };
        let record = |origin: [i16; 2], tag: &[u8; 4], body: &[u8]| {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&origin[0].to_be_bytes());
            bytes.extend_from_slice(&origin[1].to_be_bytes());
            bytes.extend_from_slice(tag);
            bytes.extend_from_slice(body);
            bytes
        };
        let records = [
            Vec::new(),
            record([300, -4], b"png ", &png(18, 19)),
            record([0, 0], b"flip", &1u16.to_be_bytes()),
            record([0, 0], b"dupe", &2u16.to_be_bytes()),
        ];
        let mut strike = Vec::new();
        strike.extend_from_slice(&20u16.to_be_bytes());
        strike.extend_from_slice(&72u16.to_be_bytes());
        let mut at = 4 + 4 * (records.len() as u32 + 1);
        for record in &records {
            strike.extend_from_slice(&at.to_be_bytes());
            at += record.len() as u32;
        }
        strike.extend_from_slice(&at.to_be_bytes());
        for record in &records {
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

    #[test]
    fn the_reader_follows_one_level_and_reads_the_png_header() {
        let bytes = table();
        let sbix = Sbix {
            table: &bytes,
            glyphs: 4,
        };
        assert_eq!(sbix.strike_count(), 1);
        let (ppem, strike) = sbix.strike(0).expect("a strike");
        assert_eq!(ppem, 20);
        assert_eq!(sbix.resolve(strike, 0), Ok(None), "no record");
        let png = Resolved {
            image_glyph: 1,
            flip: false,
            size: [18, 19],
            origin: [300, -4],
        };
        assert_eq!(sbix.resolve(strike, 1), Ok(Some(png)), "16-bit offsets");
        assert_eq!(
            sbix.resolve(strike, 2),
            Ok(Some(Resolved {
                flip: true,
                origin: [0, 0],
                ..png
            })),
            "a flip of a PNG"
        );
        assert_eq!(
            sbix.resolve(strike, 3),
            Err(()),
            "a dupe of a flip: two levels"
        );
        assert_eq!(sbix.resolve(strike, 4), Ok(None), "past maxp");
    }
}
