//! Colour bitmap glyphs (sbix, CBDT): which strike draws a glyph, what an
//! sbix record holds, and where the image goes.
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
//!   size comes from its own header; the origin offsets are 16 bits. A
//!   `dupe` or `flip` record is placed by its own origin offsets.
//! - **The box** ([`place`]): one function for the raster and for the ink
//!   box, rounded, never truncated. Apple Color Emoji's images (origin
//!   offsets 0) are centre-anchored as CoreText draws them: side
//!   `round(k × size)`, centre x half the advance after the pen, centre y
//!   0.375 em above the baseline, top-left on a whole pixel. Other faces
//!   use their origin offsets with k = 1.
//! - **Bounds** ([`MAX_SIDE`]): an sbix image, or the box it draws into,
//!   past [`MAX_SIDE`] pixels on a side fails, counted, before it is
//!   decoded (both sizes come from the record); a CBDT bitmap (at most 255
//!   px a side by its format) before it is resampled. The reader clamps
//!   every count and offset to the table, so a malformed table costs at
//!   most a walk of its own bytes.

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
    /// A PNG of this size (from its header).
    Png { size: [u32; 2] },
    /// The image of the glyph named.
    Dupe(u16),
    /// The image of the glyph named, mirrored left to right.
    Flip(u16),
    /// A graphic type KUI does not read, a PNG too short for its header,
    /// or one of no pixels or past [`MAX_SIDE`] on a side.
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
        let data = self
            .table
            .get(strike.checked_add(start as usize)?..strike.checked_add(end as usize)?)?;
        let origin = [u16_at(data, 0)? as i16, u16_at(data, 2)? as i16];
        let body = data.get(8..).unwrap_or(&[]);
        let record = match data.get(4..8)? {
            b"png " => match (u32_at(body, 16), u32_at(body, 20)) {
                (Some(w), Some(h))
                    if (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) =>
                {
                    Record::Png { size: [w, h] }
                }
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
        let sbix = Sbix {
            table: &bytes,
            glyphs: 4,
        };
        assert_eq!(sbix.strike_count(), (bytes.len() - 8) / 4);
        assert_eq!(sbix.strike(usize::MAX), None);
        assert_eq!(sbix.record(usize::MAX - 2, 1), None);
        // Glyph 1's record runs to u32::MAX.
        let (_, strike) = sbix.strike(0).expect("a strike");
        let mut long = bytes.clone();
        let end = strike + 4 + 2 * 4;
        long[end..end + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        let sbix = Sbix {
            table: &long,
            glyphs: 4,
        };
        assert_eq!(sbix.record(strike, 1), None);
        // Glyph 1's PNG header: 18 x 19, then past the largest side, then 0.
        let ihdr = strike + 4 + 5 * 4 + 8 + 16;
        assert_eq!(&bytes[ihdr..ihdr + 4], &18_u32.to_be_bytes());
        for (width, drawn) in [(MAX_SIDE, true), (MAX_SIDE + 1, false), (0, false)] {
            let mut sized = bytes.clone();
            sized[ihdr..ihdr + 4].copy_from_slice(&width.to_be_bytes());
            let sbix = Sbix {
                table: &sized,
                glyphs: 4,
            };
            assert_eq!(
                sbix.resolve(strike, 1).is_ok(),
                drawn,
                "a PNG {width} px wide"
            );
        }
    }
}
