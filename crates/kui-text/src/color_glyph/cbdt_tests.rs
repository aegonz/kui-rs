//! KUI's CBLC and CBDT readers (F-772): where each index format puts
//! a glyph's image record, what a record holds with no decode, and how a
//! raw bitmap unpacks. The builders here make the tables the corpus
//! (`raster::cbdt_corpus`) draws from.

use super::tests::png_header;
use super::*;

/// One index subtable of [`cblc`]: the glyph range its array entry gives,
/// its index and image formats, its image data offset in CBDT, and its
/// body after the 8-byte header, as written.
#[derive(Clone, Debug)]
pub(crate) struct Subtable {
    pub(crate) range: [u16; 2],
    pub(crate) index: u16,
    pub(crate) image: u16,
    pub(crate) image_data: u32,
    pub(crate) body: Vec<u8>,
}

/// One strike of [`cblc`]: ppem, bit depth, flags (1 horizontal small
/// metrics, 2 vertical), and its index subtables.
#[derive(Clone, Debug)]
pub(crate) struct Strike {
    pub(crate) ppem: u8,
    pub(crate) depth: u8,
    pub(crate) flags: u8,
    pub(crate) subtables: Vec<Subtable>,
}

/// A CBLC table of `strikes`: the size records, then each strike's index
/// subtable array, headers and bodies. A strike's glyph range is its
/// subtables'.
pub(crate) fn cblc(strikes: &[Strike]) -> Vec<u8> {
    let mut table = vec![0, 3, 0, 0];
    table.extend_from_slice(&(strikes.len() as u32).to_be_bytes());
    let mut arrays = Vec::new();
    let mut at = 8 + 48 * strikes.len();
    for strike in strikes {
        let ranges = strike.subtables.iter().map(|subtable| subtable.range);
        let first = ranges.clone().map(|range| range[0]).min().unwrap_or(0);
        let last = ranges.map(|range| range[1]).max().unwrap_or(0);
        let entries = 8 * strike.subtables.len();
        let (mut array, mut headers) = (Vec::new(), Vec::new());
        for subtable in &strike.subtables {
            array.extend_from_slice(&subtable.range[0].to_be_bytes());
            array.extend_from_slice(&subtable.range[1].to_be_bytes());
            array.extend_from_slice(&((entries + headers.len()) as u32).to_be_bytes());
            headers.extend_from_slice(&subtable.index.to_be_bytes());
            headers.extend_from_slice(&subtable.image.to_be_bytes());
            headers.extend_from_slice(&subtable.image_data.to_be_bytes());
            headers.extend_from_slice(&subtable.body);
        }
        array.extend_from_slice(&headers);
        table.extend_from_slice(&(at as u32).to_be_bytes());
        table.extend_from_slice(&(array.len() as u32).to_be_bytes());
        table.extend_from_slice(&(strike.subtables.len() as u32).to_be_bytes());
        table.extend_from_slice(&[0; 28]);
        table.extend_from_slice(&first.to_be_bytes());
        table.extend_from_slice(&last.to_be_bytes());
        table.extend_from_slice(&[strike.ppem, strike.ppem, strike.depth, strike.flags]);
        at += array.len();
        arrays.extend_from_slice(&array);
    }
    table.extend_from_slice(&arrays);
    table
}

/// A strike of `ppem` at `depth` bits with flags 1 (horizontal metrics).
pub(crate) fn strike(ppem: u8, depth: u8, subtables: Vec<Subtable>) -> Strike {
    Strike {
        ppem,
        depth,
        flags: 1,
        subtables,
    }
}

/// A subtable over glyphs `range`.
pub(crate) fn subtable(
    range: [u16; 2],
    index: u16,
    image: u16,
    image_data: u32,
    body: Vec<u8>,
) -> Subtable {
    Subtable {
        range,
        index,
        image,
        image_data,
        body,
    }
}

/// Index format 1's body: a u32 offset a glyph, then the end.
pub(crate) fn offsets32(offsets: &[u32]) -> Vec<u8> {
    offsets
        .iter()
        .flat_map(|offset| offset.to_be_bytes())
        .collect()
}

/// Index format 3's body: a u16 offset a glyph, then the end.
pub(crate) fn offsets16(offsets: &[u16]) -> Vec<u8> {
    offsets
        .iter()
        .flat_map(|offset| offset.to_be_bytes())
        .collect()
}

/// Big metrics: `w` × `h`, horizontal bearings `x`, `y` (y up to the top),
/// the advance `w`, vertical metrics 0.
pub(crate) fn big_metrics([w, h]: [u8; 2], [x, y]: [i8; 2]) -> [u8; 8] {
    [h, w, x.cast_unsigned(), y.cast_unsigned(), w, 0, 0, 0]
}

/// Small metrics, as [`big_metrics`] but for the vertical ones.
pub(crate) fn small_metrics([w, h]: [u8; 2], [x, y]: [i8; 2]) -> [u8; 5] {
    [h, w, x.cast_unsigned(), y.cast_unsigned(), w]
}

/// Index format 2's body: one image size and big metrics for every glyph.
pub(crate) fn one_size(size: u32, metrics: [u8; 8]) -> Vec<u8> {
    let mut body = size.to_be_bytes().to_vec();
    body.extend_from_slice(&metrics);
    body
}

/// Index format 4's body: numGlyphs (one less than the pairs), then
/// `(glyph, offset)` pairs, the last's offset the end.
pub(crate) fn pairs(pairs: &[(u16, u16)]) -> Vec<u8> {
    let mut body = (pairs.len() as u32)
        .saturating_sub(1)
        .to_be_bytes()
        .to_vec();
    for (glyph, offset) in pairs {
        body.extend_from_slice(&glyph.to_be_bytes());
        body.extend_from_slice(&offset.to_be_bytes());
    }
    body
}

/// Index format 5's body: one image size and big metrics, then the glyph
/// ids it holds, in order.
pub(crate) fn sparse(size: u32, metrics: [u8; 8], glyphs: &[u16]) -> Vec<u8> {
    let mut body = one_size(size, metrics);
    body.extend_from_slice(&(glyphs.len() as u32).to_be_bytes());
    for glyph in glyphs {
        body.extend_from_slice(&glyph.to_be_bytes());
    }
    body
}

/// A glyph's image record of `format`: its metrics (none for 5 and 19),
/// then for a PNG format its length and `data`, else `data`.
pub(crate) fn record(format: u16, metrics: &[u8], data: &[u8]) -> Vec<u8> {
    let mut record = metrics.to_vec();
    if matches!(format, 17..=19) {
        record.extend_from_slice(&(data.len() as u32).to_be_bytes());
    }
    record.extend_from_slice(data);
    record
}

/// A CBLC reader over `table` and `cbdt`.
fn reader<'a>(table: &'a [u8], cbdt: &'a [u8]) -> Cblc<'a> {
    Cblc { table, cbdt }
}

/// What strike `index` holds for `glyph`, with a whole walk to spend.
fn locate(cblc: &Cblc<'_>, index: usize, glyph: u16) -> Option<CbdtImage> {
    cblc.locate(index, glyph, &mut cblc.walk_budget())
}

/// The record bytes `found` names, `None` for an empty answer or `Other`.
fn bytes_of(found: Option<CbdtImage>) -> Option<[usize; 2]> {
    match found? {
        CbdtImage::Png(record) | CbdtImage::Coverage(record) => Some(record.bytes),
        CbdtImage::Other => None,
    }
}

/// A one-glyph subtable over `glyph` of `index` format, its slot 10 bytes
/// at image data offset 0, in a strike of `depth` bits.
fn one_glyph(glyph: u16, index: u16, image: u16) -> Subtable {
    let metrics = big_metrics([2, 2], [0, 2]);
    let body = match index {
        1 => offsets32(&[0, 10]),
        2 => one_size(10, metrics),
        3 => offsets16(&[0, 10]),
        4 => pairs(&[(glyph, 0), (0, 10)]),
        5 => sparse(10, metrics, &[glyph]),
        _ => Vec::new(),
    };
    subtable([glyph, glyph], index, image, 0, body)
}

/// KUI draws a PNG from a 32-bit strike and a raw bitmap from a 1-8-bit
/// one, from index subtables of formats 1-5; a raw 32-bit bitmap, a PNG
/// in a coverage strike, a composite, formats 3 and 4, another depth, a
/// format 5 bitmap whose subtable has no metrics, and an index subtable
/// of no known format are images KUI does not draw. The subtable read is
/// the first whose range holds the glyph; a glyph outside the strike's
/// range, or between subtables, has none.
#[test]
fn the_cblc_reader_locates_what_kui_draws() {
    let metrics = big_metrics([2, 2], [0, 2]);
    let table = cblc(&[
        strike(
            109,
            32,
            vec![
                subtable([1, 3], 1, 17, 0, offsets32(&[0, 10, 20, 30])),
                one_glyph(4, 2, 18),
                one_glyph(5, 3, 19),
                one_glyph(6, 1, 1),
                one_glyph(7, 2, 5),
                one_glyph(8, 1, 6),
                one_glyph(9, 4, 17),
                one_glyph(10, 1, 8),
                one_glyph(11, 5, 19),
                subtable([12, 12], 6, 17, 0, offsets32(&[0, 10])),
                subtable([12, 13], 1, 17, 0, offsets32(&[0, 10, 20])),
                one_glyph(15, 1, 3),
                one_glyph(16, 1, 4),
                one_glyph(17, 1, 9),
            ],
        ),
        strike(
            16,
            8,
            vec![
                subtable([1, 2], 3, 7, 0, offsets16(&[0, 10, 20])),
                one_glyph(3, 1, 17),
                one_glyph(4, 1, 1),
                one_glyph(5, 5, 2),
                one_glyph(6, 1, 5),
                subtable([7, 7], 5, 5, 0, sparse(4, metrics, &[7])),
            ],
        ),
        strike(16, 4, vec![one_glyph(1, 1, 2)]),
        strike(16, 16, vec![one_glyph(1, 1, 1)]),
        strike(0, 8, vec![one_glyph(1, 1, 1)]),
    ]);
    let cblc = reader(&table, &[]);
    assert_eq!(cblc.strike_count(), 5);
    assert_eq!(cblc.strike(0), Some((109, 32, false)));
    assert_eq!(cblc.strike(1), Some((16, 8, false)));
    assert_eq!(cblc.strike(5), None);
    let png = |strike, glyph| matches!(locate(&cblc, strike, glyph), Some(CbdtImage::Png(_)));
    let coverage =
        |strike, glyph| matches!(locate(&cblc, strike, glyph), Some(CbdtImage::Coverage(_)));
    let other = |strike, glyph| locate(&cblc, strike, glyph) == Some(CbdtImage::Other);
    for glyph in [1, 2, 3, 4, 5, 9, 11, 13] {
        assert!(png(0, glyph), "glyph {glyph}");
    }
    for glyph in [6, 7, 8] {
        assert!(other(0, glyph), "raw 32-bit {glyph}");
    }
    assert!(other(0, 10), "a composite (8)");
    assert!(other(0, 12), "the first subtable that holds it: format 6");
    assert!(other(0, 15), "image format 3");
    assert!(other(0, 16), "image format 4");
    assert!(other(0, 17), "a composite (9)");
    assert_eq!(locate(&cblc, 0, 14), None, "between subtables");
    assert_eq!(locate(&cblc, 0, 0), None, "before the strike's range");
    assert_eq!(locate(&cblc, 0, 18), None, "past the strike's range");
    assert!(coverage(1, 1), "8-bit format 7 (index format 3)");
    assert!(other(1, 3), "a PNG in a coverage strike");
    assert!(coverage(1, 4));
    assert!(coverage(1, 5), "index format 5");
    assert!(
        other(1, 6),
        "format 5 with no metrics in its index subtable"
    );
    assert!(coverage(1, 7), "format 5 under index format 5, at its size");
    assert!(coverage(2, 1), "4-bit format 2");
    assert!(other(3, 1), "16 bits");
    assert_eq!(
        locate(&cblc, 4, 1),
        None,
        "a strike of ppem 0 holds nothing"
    );
}

/// Each index format puts the glyph's record where the spec says, at
/// image data offset 100: formats 1 and 3 between the glyph's offset and
/// the next, 2 at its size times the glyph's place, 4 between its pair's
/// offset and the next pair's, 5 at its size times its place in the
/// glyph array. An end at or before the start, a size of 0, or a glyph a
/// sparse subtable lacks is an empty slot: the strike holds nothing.
#[test]
fn each_index_format_locates_its_slot() {
    let metrics = big_metrics([3, 2], [1, 2]);
    let held = BitmapMetrics {
        size: [3, 2],
        bearing: [1, 2],
    };
    let table = cblc(&[strike(
        20,
        32,
        vec![
            subtable([1, 4], 1, 17, 100, offsets32(&[0, 10, 10, 30, 20])),
            subtable([11, 14], 3, 17, 100, offsets16(&[0, 10, 10, 30, 20])),
            subtable([21, 23], 2, 17, 100, one_size(12, metrics)),
            subtable([24, 24], 2, 17, 100, one_size(0, metrics)),
            subtable(
                [31, 39],
                4,
                17,
                100,
                pairs(&[(31, 0), (33, 10), (35, 30), (36, 30), (0, 50)]),
            ),
            subtable([41, 41], 4, 17, 100, pairs(&[(41, 0), (0, 100)])),
            subtable([51, 59], 5, 17, 100, sparse(8, metrics, &[51, 53, 59])),
        ],
    )]);
    let cblc = reader(&table, &[]);
    let slot = |glyph| bytes_of(locate(&cblc, 0, glyph));
    for base in [1, 11] {
        assert_eq!(slot(base), Some([100, 110]), "glyph {base}");
        assert_eq!(slot(base + 1), None, "equal offsets: an empty slot");
        assert_eq!(slot(base + 2), Some([110, 130]));
        assert_eq!(slot(base + 3), None, "a falling offset: an empty slot");
    }
    assert_eq!(slot(21), Some([100, 112]));
    assert_eq!(slot(23), Some([124, 136]));
    assert_eq!(slot(24), None, "a size of 0");
    assert_eq!(slot(31), Some([100, 110]));
    assert_eq!(slot(32), None, "not among the pairs");
    assert_eq!(slot(33), Some([110, 130]));
    assert_eq!(slot(35), None, "equal offsets");
    assert_eq!(slot(36), Some([130, 150]), "the last pair's end");
    assert_eq!(slot(41), Some([100, 200]), "one glyph, its end glyph 0");
    assert_eq!(slot(51), Some([100, 108]));
    assert_eq!(slot(53), Some([108, 116]));
    assert_eq!(slot(59), Some([116, 124]));
    assert_eq!(slot(52), None, "not in the glyph array");
    let Some(CbdtImage::Png(record)) = locate(&cblc, 0, 23) else {
        panic!("a PNG");
    };
    assert_eq!(
        (record.format, record.metrics),
        (17, Some(held)),
        "format 2's metrics"
    );
    let Some(CbdtImage::Png(record)) = locate(&cblc, 0, 53) else {
        panic!("a PNG");
    };
    assert_eq!(record.metrics, Some(held), "format 5's metrics");
    let Some(CbdtImage::Png(record)) = locate(&cblc, 0, 3) else {
        panic!("a PNG");
    };
    assert_eq!(record.metrics, None, "format 1 has none");
}

/// A fixed-seed source of small numbers (xorshift) for [`random_strike`].
struct Seed(u64);

impl Seed {
    /// The next number below `n`.
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(n)) as u32
    }
}

/// A strike `seed` makes: 32-bit with PNG records (formats 17-19) or
/// 8-bit with raw ones (1, 2, 6, 7), ppem 1-200, and 1-4 index subtables
/// of format 1, 2, 3 or 5 over sorted glyph ranges with gaps between
/// them: offsets that mostly rise but repeat or fall, sizes of 0, sparse
/// glyph arrays, and image data anywhere in the first 1000 bytes.
fn random_strike(seed: &mut Seed) -> Strike {
    let png = seed.below(2) == 0;
    let mut subtables = Vec::new();
    let mut first = 1 + seed.below(4) as u16;
    for _ in 0..=seed.below(4) {
        let last = first + seed.below(6) as u16;
        let index = [1, 2, 3, 5][seed.below(4) as usize];
        let image = if png {
            17 + seed.below(3) as u16
        } else {
            [1, 2, 6, 7][seed.below(4) as usize]
        };
        let extent = [seed.below(20) as u8, seed.below(20) as u8];
        let bearing = [seed.below(21) as i8 - 10, seed.below(21) as i8 - 10];
        let metrics = big_metrics(extent, bearing);
        let mut offsets = vec![seed.below(50)];
        for _ in first..=last {
            let before = offsets[offsets.len() - 1];
            offsets.push(match seed.below(5) {
                0 => before,
                1 => before.saturating_sub(seed.below(20)),
                _ => before + 1 + seed.below(40),
            });
        }
        let size = if seed.below(5) == 0 {
            0
        } else {
            1 + seed.below(40)
        };
        let body = match index {
            1 => offsets32(&offsets),
            3 => offsets16(&offsets.iter().map(|&at| at as u16).collect::<Vec<_>>()),
            2 => one_size(size, metrics),
            _ => {
                let held: Vec<u16> = (first..=last).filter(|_| seed.below(2) == 0).collect();
                sparse(size, metrics, &held)
            }
        };
        subtables.push(subtable(
            [first, last],
            index,
            image,
            seed.below(1000),
            body,
        ));
        first = last + 1 + seed.below(3) as u16;
    }
    Strike {
        ppem: 1 + seed.below(200) as u8,
        depth: if png { 32 } else { 8 },
        flags: 1 + seed.below(2) as u8,
        subtables,
    }
}

/// Design r2's oracle (section 5): read-fonts 0.37 locates CBLC records
/// apart from KUI's reader. Over 400 tables a fixed seed makes
/// ([`random_strike`]), every glyph from 0 to past the last is asked of
/// every strike: where read-fonts finds a record with bytes (index formats
/// 1, 2, 3 and 5), KUI locates the same bytes in CBDT, the same image
/// format and the same index metrics; where read-fonts finds none or an
/// empty one, KUI holds nothing. Index format 4 is left out: read-fonts
/// searches its end pair too (glyph 0 by custom), so the slot it finds
/// there is not the spec's; the corpus checks format 4 by hand.
#[test]
fn the_cblc_reader_locates_as_read_fonts_does() {
    use read_fonts::tables::cblc::Cblc as ReadFonts;
    use read_fonts::types::GlyphId;
    use read_fonts::{FontData, FontRead};
    let mut seed = Seed(0x9e37_79b9_7f4a_7c15);
    // Asked glyphs by the index format of the subtable over them (0 for
    // none): records compared, and answers of nothing.
    let mut compared = [0_usize; 6];
    let mut empty = [0_usize; 6];
    for table_number in 0..400 {
        let strikes: Vec<Strike> = (0..=seed.below(3))
            .map(|_| random_strike(&mut seed))
            .collect();
        let table = cblc(&strikes);
        let ours = reader(&table, &[]);
        let theirs = ReadFonts::read(FontData::new(&table)).expect("read-fonts reads it");
        for (index, strike) in strikes.iter().enumerate() {
            let size = &theirs.bitmap_sizes()[index];
            let last = strike.subtables[strike.subtables.len() - 1].range[1];
            for glyph in 0..=last + 2 {
                let name = format!("table {table_number}, strike {index}, glyph {glyph}");
                let held = locate(&ours, index, glyph);
                let format = strike
                    .subtables
                    .iter()
                    .find(|subtable| (subtable.range[0]..=subtable.range[1]).contains(&glyph))
                    .map_or(0, |subtable| usize::from(subtable.index));
                match size.location(theirs.offset_data(), GlyphId::new(u32::from(glyph))) {
                    Ok(location) if !location.is_empty() => {
                        let Some(CbdtImage::Png(record) | CbdtImage::Coverage(record)) = held
                        else {
                            panic!("{name}: KUI holds {held:?}");
                        };
                        let metrics = location.metrics.map(|metrics| BitmapMetrics {
                            size: [u32::from(metrics.width), u32::from(metrics.height)],
                            bearing: [
                                i16::from(metrics.hori_bearing_x.get()),
                                i16::from(metrics.hori_bearing_y.get()),
                            ],
                        });
                        let start = location.data_offset;
                        assert_eq!(
                            (record.format, record.bytes, record.metrics),
                            (
                                location.format,
                                [start, start + location.data_size],
                                metrics
                            ),
                            "{name}"
                        );
                        compared[format] += 1;
                    }
                    _ => {
                        assert_eq!(held, None, "{name}");
                        empty[format] += 1;
                    }
                }
            }
        }
    }
    for format in [1, 2, 3, 5] {
        assert!(
            compared[format] > 200 && empty[format] > 20,
            "index format {format}: {compared:?} compared, {empty:?} empty"
        );
    }
}

/// Index format 4 is searched in halves over its sorted pairs: every
/// glyph of a long one is found (a search that steps `low` to `2 × i`
/// instead of `i + 1` misses some, and swash's loops forever on a glyph
/// past the first). Duplicate and unsorted ids give what the search
/// finds, exactly, and a glyph count past the table is clamped to it.
#[test]
fn index_format_4_is_searched_in_halves() {
    let glyphs: Vec<u16> = (1..=12).collect();
    let mut list: Vec<(u16, u16)> = glyphs.iter().map(|&g| (g, g * 10)).collect();
    list.push((0, 130));
    let long = cblc(&[strike(
        20,
        32,
        vec![subtable([1, 13], 4, 17, 0, pairs(&list))],
    )]);
    let cblc_long = reader(&long, &[]);
    for &glyph in &glyphs {
        let start = usize::from(glyph) * 10;
        assert_eq!(
            bytes_of(locate(&cblc_long, 0, glyph)),
            Some([start, start + 10]),
            "glyph {glyph}"
        );
    }
    assert_eq!(locate(&cblc_long, 0, 13), None, "the end glyph is not held");
    let one = cblc(&[strike(
        20,
        32,
        vec![subtable([1, 2], 4, 17, 0, pairs(&[(1, 0), (0, 100)]))],
    )]);
    let cblc_one = reader(&one, &[]);
    assert_eq!(locate(&cblc_one, 0, 2), None, "past its one glyph");
    // Duplicates: [5, 5, 7] finds the middle 5. Unsorted: [9, 8, 10]
    // finds 8 (the middle) and 10, and misses 9.
    let odd = cblc(&[strike(
        20,
        32,
        vec![
            subtable(
                [5, 7],
                4,
                17,
                0,
                pairs(&[(5, 0), (5, 10), (7, 20), (0, 30)]),
            ),
            subtable(
                [8, 10],
                4,
                17,
                0,
                pairs(&[(9, 0), (8, 10), (10, 20), (0, 30)]),
            ),
        ],
    )]);
    let cblc_odd = reader(&odd, &[]);
    assert_eq!(bytes_of(locate(&cblc_odd, 0, 5)), Some([10, 20]));
    assert_eq!(bytes_of(locate(&cblc_odd, 0, 7)), Some([20, 30]));
    assert_eq!(bytes_of(locate(&cblc_odd, 0, 8)), Some([10, 20]));
    assert_eq!(locate(&cblc_odd, 0, 9), None, "unsorted: 9 is missed");
    assert_eq!(bytes_of(locate(&cblc_odd, 0, 10)), Some([20, 30]));
    // numGlyphs u32::MAX: the subtable is the table's last bytes, so the
    // clamp leaves exactly its pairs.
    let mut huge = long.clone();
    let count = huge.len() - 4 * list.len() - 4;
    huge[count..count + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    let cblc_huge = reader(&huge, &[]);
    for &glyph in &glyphs {
        assert!(locate(&cblc_huge, 0, glyph).is_some(), "glyph {glyph}");
    }
}

/// Every offset sum is checked: an image data offset near `u32::MAX`
/// plus a glyph's offset, and a format 2 size of `u32::MAX` times a
/// glyph's place, locate records past any table (on a 64-bit target they
/// do not wrap), which no CBDT holds.
#[test]
fn offsets_that_wrap_u32_land_past_cbdt() {
    let near = u32::MAX - 0xF;
    let metrics = big_metrics([2, 2], [0, 2]);
    let table = cblc(&[strike(
        20,
        32,
        vec![
            subtable([1, 1], 1, 17, near, offsets32(&[0x20, 0x30])),
            subtable([2, 2], 3, 17, near, offsets16(&[0x20, 0x30])),
            subtable([3, 4], 2, 17, 0, one_size(u32::MAX, metrics)),
            subtable([5, 5], 4, 17, near, pairs(&[(5, 0x20), (0, 0x30)])),
            subtable([6, 7], 5, 17, 0, sparse(u32::MAX, metrics, &[6, 7])),
        ],
    )]);
    let cbdt = vec![0; 64];
    let cblc = reader(&table, &cbdt);
    let wide = usize::try_from(near).expect("a 64-bit target") + 0x20;
    assert_eq!(bytes_of(locate(&cblc, 0, 1)), Some([wide, wide + 0x10]));
    assert_eq!(bytes_of(locate(&cblc, 0, 2)), Some([wide, wide + 0x10]));
    let max = u32::MAX as usize;
    assert_eq!(bytes_of(locate(&cblc, 0, 4)), Some([max, 2 * max]));
    assert_eq!(bytes_of(locate(&cblc, 0, 5)), Some([wide, wide + 0x10]));
    assert_eq!(bytes_of(locate(&cblc, 0, 7)), Some([max, 2 * max]));
    for glyph in 1..=7 {
        let Some(CbdtImage::Png(record)) = locate(&cblc, 0, glyph) else {
            continue;
        };
        assert_eq!(cblc.read(0, record), None, "glyph {glyph}");
    }
}

/// A format 5 bitmap has no size of its own: it is drawn only when its
/// index subtable's size is its bitmap's (w × h × depth bits, whole
/// bytes), not shorter or longer.
#[test]
fn a_format_5_bitmap_is_drawn_only_at_its_size() {
    let located = |depth: u8, size: u32, [w, h]: [u8; 2]| {
        let metrics = big_metrics([w, h], [0, 0]);
        let table = cblc(&[strike(
            20,
            depth,
            vec![subtable([1, 1], 2, 5, 0, one_size(size, metrics))],
        )]);
        let cblc = reader(&table, &[]);
        matches!(locate(&cblc, 0, 1), Some(CbdtImage::Coverage(_)))
    };
    assert!(located(8, 4, [2, 2]));
    assert!(!located(8, 3, [2, 2]), "short");
    assert!(!located(8, 5, [2, 2]), "long");
    assert!(located(1, 2, [3, 3]), "9 bits: 2 bytes");
    assert!(!located(1, 1, [3, 3]));
    assert!(located(4, 3, [5, 1]), "20 bits: 3 bytes");
    assert!(located(2, 1, [2, 2]), "8 bits: 1 byte");
}

/// Strikes that share one index array cost one walk of the table, not one
/// a strike: here 50 entries share one subtable, so the budget (the
/// table's length over 8) runs out in the second strike's walk, and a
/// glyph search with none left finds nothing.
#[test]
fn strikes_sharing_an_array_cost_one_walk() {
    let (strikes, entries) = (3_usize, 50_u16);
    let header = 8 * usize::from(entries);
    let mut array = Vec::new();
    for glyph in 0..entries {
        array.extend_from_slice(&glyph.to_be_bytes());
        array.extend_from_slice(&glyph.to_be_bytes());
        array.extend_from_slice(&(header as u32).to_be_bytes());
    }
    array.extend_from_slice(&[0, 1, 0, 17, 0, 0, 0, 0]);
    array.extend_from_slice(&offsets32(&[0, 10]));
    let mut table = vec![0, 3, 0, 0];
    table.extend_from_slice(&(strikes as u32).to_be_bytes());
    for _ in 0..strikes {
        table.extend_from_slice(&((8 + 48 * strikes) as u32).to_be_bytes());
        table.extend_from_slice(&(array.len() as u32).to_be_bytes());
        table.extend_from_slice(&u32::from(entries).to_be_bytes());
        table.extend_from_slice(&[0; 28]);
        // A range past every subtable: each search walks all 50.
        table.extend_from_slice(&0u16.to_be_bytes());
        table.extend_from_slice(&60u16.to_be_bytes());
        table.extend_from_slice(&[20, 20, 32, 1]);
    }
    table.extend_from_slice(&array);
    let cblc = reader(&table, &[]);
    let mut budget = cblc.walk_budget();
    assert!(budget < 2 * 50, "{budget}");
    for strike in 0..strikes {
        assert_eq!(cblc.locate(strike, 55, &mut budget), None);
    }
    assert_eq!(budget, 0, "the second strike's walk stops at the budget");
    assert_eq!(cblc.locate(0, 49, &mut budget), None, "none left");
    assert!(matches!(
        locate(&cblc, 0, 49),
        Some(CbdtImage::Png(CbdtRecord { bytes: [0, 10], .. }))
    ));
}

/// A malformed CBLC costs at most a walk of its own bytes: its counts are
/// clamped to the room the table has, and every prefix reads without a
/// panic and finds nothing the whole table does not, or finds a glyph KUI
/// does not draw (a subtable cut short).
#[test]
fn a_malformed_cblc_is_bounded() {
    let metrics = big_metrics([2, 2], [0, 2]);
    let mut table = cblc(&[strike(
        20,
        32,
        vec![
            subtable([1, 3], 1, 17, 0, offsets32(&[0, 10, 20, 30])),
            subtable([4, 4], 1, 17, 0, offsets32(&[30, 40])),
            subtable([5, 6], 4, 17, 0, pairs(&[(5, 0), (6, 10), (0, 20)])),
            subtable([7, 8], 5, 17, 0, sparse(10, metrics, &[7, 8])),
        ],
    )]);
    table[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(reader(&table, &[]).strike_count(), (table.len() - 8) / 48);
    // The subtable count runs to u32::MAX: the walk stops at the table.
    table[8 + 8..8 + 12].copy_from_slice(&u32::MAX.to_be_bytes());
    let whole = reader(&table, &[]);
    assert!(matches!(locate(&whole, 0, 4), Some(CbdtImage::Png(_))));
    assert_eq!(locate(&whole, 0, 9), None);
    for len in 0..=table.len() {
        let cut = reader(&table[..len], &[]);
        for glyph in 0..10 {
            match locate(&cut, 0, glyph) {
                None | Some(CbdtImage::Other) => {}
                found => assert_eq!(locate(&whole, 0, glyph), found, "{len}, glyph {glyph}"),
            }
        }
        let _ = (cut.strike_count(), cut.strike(0), cut.strike(usize::MAX));
    }
}

/// A CBLC of one 20 ppem strike at `depth` with `flags`, one subtable of
/// `index` format 1 over glyph 1 whose slot is all of `cbdt` past its
/// 4-byte header: the record [`CbdtBitmap::read`] reads.
fn read_one(depth: u8, flags: u8, format: u16, record: &[u8]) -> Option<CbdtBitmap> {
    let mut cbdt = vec![0, 3, 0, 0];
    cbdt.extend_from_slice(record);
    let table = cblc(&[Strike {
        ppem: 20,
        depth,
        flags,
        subtables: vec![subtable(
            [1, 1],
            1,
            format,
            4,
            offsets32(&[0, record.len() as u32]),
        )],
    }]);
    let cblc = reader(&table, &cbdt);
    let (CbdtImage::Png(found) | CbdtImage::Coverage(found)) = locate(&cblc, 0, 1)? else {
        return None;
    };
    cblc.read(0, found)
}

/// A record is read inside its slot with no decode: a raw bitmap's size
/// and bearings are its metrics' (small or big), its bits exactly the
/// bytes its size needs (more are left; fewer fail); a PNG's size is its
/// header's whatever its metrics say, its bearings its metrics' (format
/// 19's none: 0), its bytes its length's. Small metrics a strike's flags
/// call vertical give the index subtable's bearings, else 0; big metrics
/// keep theirs.
#[test]
fn a_cbdt_record_reads_with_no_decode() {
    let small = small_metrics([3, 2], [1, 5]);
    let big = big_metrics([3, 2], [1, 5]);
    // 1-bit, byte-aligned (format 1): a byte a row; bit-aligned (format
    // 2): 6 bits in one byte.
    let one = read_one(1, 1, 1, &record(1, &small, &[0xA0, 0x40, 0xFF])).expect("format 1");
    assert_eq!((one.size, one.origin), ([3, 2], [1, 3]));
    assert_eq!(
        one.data,
        [4 + 5, 4 + 5 + 2],
        "two rows, the third byte left"
    );
    assert_eq!(
        one.raw,
        Some(RawBits {
            depth: 1,
            bit_aligned: false
        })
    );
    let two = read_one(1, 1, 2, &record(2, &small, &[0xA8])).expect("format 2");
    assert_eq!(
        (two.data, two.raw.map(|raw| raw.bit_aligned)),
        ([9, 10], Some(true))
    );
    let six = read_one(8, 1, 6, &record(6, &big, &[7; 6])).expect("format 6");
    assert_eq!((six.size, six.origin, six.data), ([3, 2], [1, 3], [12, 18]));
    let seven = read_one(4, 1, 7, &record(7, &big, &[7; 3])).expect("format 7");
    assert_eq!(seven.data, [12, 15], "24 bits");
    assert_eq!(read_one(8, 1, 6, &record(6, &big, &[7; 5])), None, "short");
    assert_eq!(read_one(4, 1, 7, &record(7, &big, &[7; 2])), None, "short");
    // Vertical small metrics place at 0 (or by the index subtable's big
    // metrics); big ones keep their bearings.
    let vertical = read_one(1, 2, 1, &record(1, &small, &[0; 2])).expect("vertical");
    assert_eq!(vertical.origin, [0, -2]);
    let index_metrics = BitmapMetrics {
        size: [9, 9],
        bearing: [-4, 7],
    };
    let mut cbdt = vec![0, 3, 0, 0];
    cbdt.extend_from_slice(&record(1, &small, &[0; 2]));
    let under_2 = CbdtRecord {
        format: 1,
        bytes: [4, cbdt.len()],
        metrics: Some(index_metrics),
    };
    let placed =
        |vertical| CbdtBitmap::read(&cbdt, under_2, 1, vertical).map(|bitmap| bitmap.origin);
    assert_eq!(placed(true), Some([-4, 5]), "the index subtable's bearings");
    assert_eq!(placed(false), Some([1, 3]), "its own");
    let vertical = read_one(8, 2, 6, &record(6, &big, &[0; 6])).expect("vertical, big");
    assert_eq!(vertical.origin, [1, 3]);
    // A side of 0 is a glyph with no image, and needs no bits.
    let empty = read_one(1, 1, 1, &record(1, &small_metrics([0, 4], [1, 5]), &[])).expect("0 wide");
    assert_eq!((empty.size, empty.data), ([0, 4], [9, 9]));
    // PNGs: the header's size, the metrics' bearings.
    let png = png_header(40, 30, 8);
    let seventeen = read_one(32, 1, 17, &record(17, &small, &png)).expect("format 17");
    assert_eq!((seventeen.size, seventeen.origin), ([40, 30], [1, -25]));
    assert_eq!((seventeen.data, seventeen.raw), ([13, 13 + 29], None));
    let eighteen = read_one(32, 1, 18, &record(18, &big, &png)).expect("format 18");
    assert_eq!((eighteen.origin, eighteen.data), ([1, -25], [16, 16 + 29]));
    let nineteen = read_one(32, 1, 19, &record(19, &[], &png)).expect("format 19");
    assert_eq!((nineteen.origin, nineteen.data), ([0, -30], [8, 8 + 29]));
    // A length past the record, a header KUI refuses, metrics cut short.
    let mut long = record(17, &small, &png);
    long[5..9].copy_from_slice(&30_u32.to_be_bytes());
    assert_eq!(read_one(32, 1, 17, &long), None, "a length past the slot");
    let past = png_header(MAX_SIDE + 1, 1, 8);
    assert_eq!(read_one(32, 1, 17, &record(17, &small, &past)), None);
    assert_eq!(read_one(32, 1, 17, &small[..4]), None, "no metrics");
    assert_eq!(read_one(32, 1, 18, &big[..7]), None, "no metrics");
    assert_eq!(read_one(32, 1, 19, &[0, 0, 0]), None, "no length");
}

/// A record whose slot runs past CBDT, or that starts past it, reads as
/// nothing (the glyph fails), and so does a format 5 or 19 record past
/// its subtable's image data.
#[test]
fn a_record_outside_cbdt_reads_as_nothing() {
    let png = png_header(4, 4, 8);
    let rec = record(19, &[], &png);
    let mut cbdt = vec![0, 3, 0, 0];
    cbdt.extend_from_slice(&rec);
    let fits = CbdtRecord {
        format: 19,
        bytes: [4, 4 + rec.len()],
        metrics: None,
    };
    let at = |bytes| CbdtRecord { bytes, ..fits };
    assert!(CbdtBitmap::read(&cbdt, fits, 32, false).is_some());
    assert_eq!(
        CbdtBitmap::read(&cbdt, at([4, 5 + rec.len()]), 32, false),
        None
    );
    assert_eq!(
        CbdtBitmap::read(&cbdt, at([usize::MAX - 1, usize::MAX]), 32, false),
        None
    );
    assert_eq!(
        CbdtBitmap::read(&cbdt, at([8, 4]), 32, false),
        None,
        "inside out"
    );
    let five = CbdtRecord {
        format: 5,
        bytes: [4, 8],
        metrics: None,
    };
    assert_eq!(CbdtBitmap::read(&cbdt, five, 8, false), None, "no metrics");
    let unknown = CbdtRecord { format: 3, ..fits };
    assert_eq!(CbdtBitmap::read(&cbdt, unknown, 32, false), None);
}

/// Raw coverage unpacks most significant bits first, to 0-255: 1-bit to
/// 0 or 255, 2-bit by 85 at shifts 6, 4, 2, 0, 4-bit by 17. Byte-aligned
/// rows start each on a byte; bit-aligned rows run on.
#[test]
fn raw_bitmaps_unpack_exactly() {
    let unpacked = |bits: &[u8], size: [u32; 2], depth: u8, bit_aligned: bool| {
        let mut out = vec![9; 3];
        let raw = RawBits { depth, bit_aligned };
        unpack(bits, size, raw, &mut out).then_some(out)
    };
    // 1-bit, 3 × 2: rows 101 and 010.
    let rows = [255, 0, 255, 0, 255, 0].to_vec();
    assert_eq!(
        unpacked(&[0xA0, 0x40], [3, 2], 1, false),
        Some(rows.clone())
    );
    assert_eq!(unpacked(&[0xA8], [3, 2], 1, true), Some(rows));
    // 2-bit, a byte of 0 1 2 3, then 3 2 1 0.
    let ramp = [0, 85, 170, 255];
    assert_eq!(unpacked(&[0x1B], [4, 1], 2, false), Some(ramp.to_vec()));
    assert_eq!(
        unpacked(&[0x1B, 0xE4], [2, 4], 2, true),
        Some([0, 85, 170, 255, 255, 170, 85, 0].to_vec())
    );
    // 2-bit, 3 wide byte-aligned: the fourth pixel of each byte is padding.
    assert_eq!(
        unpacked(&[0x1B, 0xE4], [3, 2], 2, false),
        Some([0, 85, 170, 255, 170, 85].to_vec())
    );
    // 4-bit: high nibble first, then low; 3 wide bit-aligned runs on.
    assert_eq!(
        unpacked(&[0x0F, 0x80, 0x1E, 0x70], [3, 2], 4, false),
        Some([0, 255, 136, 17, 238, 119].to_vec())
    );
    assert_eq!(
        unpacked(&[0x0F, 0x81, 0xE7], [3, 2], 4, true),
        Some([0, 255, 136, 17, 238, 119].to_vec())
    );
    // 8-bit is the bytes.
    assert_eq!(
        unpacked(&[1, 2, 3, 4], [2, 2], 8, true),
        Some([1, 2, 3, 4].to_vec())
    );
    // Short: nothing, and `out` cleared; a side of 0: nothing to unpack.
    assert_eq!(unpacked(&[0xA0], [3, 2], 1, false), None);
    assert_eq!(unpacked(&[0x0F, 0x81], [3, 2], 4, true), None);
    let mut out = vec![9];
    let raw = RawBits {
        depth: 1,
        bit_aligned: false,
    };
    assert!(!unpack(&[], [1, 1], raw, &mut out));
    assert!(out.is_empty());
    assert_eq!(unpacked(&[], [0, 4], 2, false), Some(Vec::new()));
    assert_eq!(unpacked(&[], [4, 0], 4, true), Some(Vec::new()));
    // A depth KUI does not draw: nothing, with no panic.
    for depth in [0, 3, 16, 32] {
        assert_eq!(unpacked(&[0xFF; 64], [2, 2], depth, false), None, "{depth}");
    }
}

/// [`RawBits::len`]: whole bytes a row byte-aligned, whole bytes in all
/// bit-aligned, saturating rather than overflowing past any table.
#[test]
fn a_raw_bitmap_needs_its_bytes() {
    let len = |depth, bit_aligned, size| RawBits { depth, bit_aligned }.len(size);
    assert_eq!(len(1, false, [3, 2]), 2);
    assert_eq!(len(1, true, [3, 3]), 2);
    assert_eq!(len(2, false, [5, 3]), 6);
    assert_eq!(len(4, true, [5, 1]), 3);
    assert_eq!(len(8, false, [255, 255]), 65_025);
    assert!(len(8, true, [u32::MAX, u32::MAX]) > u64::from(u32::MAX).pow(2) / 8);
    assert!(len(8, false, [u32::MAX, u32::MAX]) > u64::from(u32::MAX));
}
