//! F-772's malformed-font corpus, CBDT part: index subtables of every
//! format, image records of every format, raw coverage at every depth,
//! and the strikes and offsets a malformed CBLC can give, each held to the
//! outcome F-772's design wrote before KUI located a CBDT image of its
//! own, through [`super::color_corpus`]'s bounded harness. Then the
//! differential test: on every fixture swash's colour bitmap path
//! survives, KUI's reader and decode give swash's pixels and placement
//! exactly.
//!
//! Its broken copies, each failing the tests named: format 4's search
//! skipping an entry (`sparse_index_formats_draw_and_miss_exactly`, and
//! `cbdt_tests`'); no check of a raw record's length
//! (`raw_records_are_sized_exactly`) or of the bytes `unpack` reads
//! (`cbdt_tests`'); pixels read least significant first
//! (`raw_coverage_draws_exactly`, the differential); a PNG sized by its
//! metrics, not its header (`png_records_draw_by_their_header`, the
//! differential); an empty slot read as a record
//! (`empty_slots_hold_nothing`); no zero-side check
//! (`records_kui_does_not_draw_are_refused`); swash's advance
//! (`a_face_with_no_long_metrics_draws`,
//! `the_bitmap_advance_is_read_fonts`); vertical small metrics' own
//! bearings (the differential); no give-back
//! (`a_large_colour_glyph_s_buffers_are_given_back`); a ppem-0 strike
//! held (`a_cbdt_strike_of_ppem_0_holds_nothing`, since an outline case
//! requires no strike, and `cbdt_tests`). The walk unbudgeted and the
//! source guard's copies fail `cbdt_tests` and
//! `tests/colour_bitmap_guard.rs`.

use swash::FontRef;
use swash::scale::StrikeWith;

use super::color_corpus::{
    Ask, DRAWING, Ended, Expect, bounded, check_all, chunk, file, ihdr, rgba8, rgba8_runs, rgba16,
    tile, tiles, zlib_bomb,
};
use super::color_tests::{font_file, tables_of, tuffy_glyph};
use super::*;
use crate::color_glyph::cbdt_tests::{
    Strike, Subtable, big_metrics, cblc, offsets16, offsets32, one_size, pairs, record,
    small_metrics, sparse, strike, subtable,
};
use crate::color_glyph::{CbdtBitmap, CbdtImage, Cblc, MAX_SIDE, RawBits, unpack};
use crate::library::tests::TUFFY;

/// Tuffy with `strikes`' CBLC and a CBDT of `images`, one after another
/// after its 4-byte header (the first at offset 4).
pub(super) fn cbdt_face(strikes: &[Strike], images: &[Vec<u8>]) -> Vec<u8> {
    cbdt_face_of(TUFFY, strikes, images, |_| {})
}

/// [`cbdt_face`] over the font file `font`, its CBLC as `patch` leaves it.
fn cbdt_face_of(
    font: &[u8],
    strikes: &[Strike],
    images: &[Vec<u8>],
    patch: impl FnOnce(&mut Vec<u8>),
) -> Vec<u8> {
    let mut cbdt = vec![0, 3, 0, 0];
    for image in images {
        cbdt.extend_from_slice(image);
    }
    let mut table = cblc(strikes);
    patch(&mut table);
    let mut tables = tables_of(font);
    tables.push((*b"CBLC", table));
    tables.push((*b"CBDT", cbdt));
    font_file(&tables)
}

/// `A`'s glyph id in Tuffy: the glyph every case asks for. The glyphs
/// around it are fillers in the tables, never asked.
fn a() -> u16 {
    tuffy_glyph('A')
}

/// An index subtable of format 1 over `A` alone whose one slot is all of
/// an image `len` bytes long at CBDT offset 4.
fn format_1(image: u16, len: usize) -> Subtable {
    subtable([a(), a()], 1, image, 4, offsets32(&[0, len as u32]))
}

/// `A`'s image `image` of `format`, alone in a 20 ppem strike of `depth`
/// with `flags`, located by an index subtable of format 1.
fn one(depth: u8, flags: u8, format: u16, image: Vec<u8>) -> Vec<u8> {
    let strike = Strike {
        ppem: 20,
        depth,
        flags,
        subtables: vec![format_1(format, image.len())],
    };
    cbdt_face(&[strike], &[image])
}

/// Tuffy with CBLC and CBDT whose one 20 ppem, 32-bit strike holds `ch`'s
/// image: a format 17 record of `png` with small metrics 1 × 1 and
/// bearings 0 (its PNG header's size wins).
pub(super) fn cbdt_png_face(ch: char, png: &[u8]) -> Vec<u8> {
    let image = record(17, &small_metrics([1, 1], [0, 0]), png);
    let glyph = tuffy_glyph(ch);
    let strike = strike(
        20,
        32,
        vec![subtable(
            [glyph, glyph],
            1,
            17,
            4,
            offsets32(&[0, image.len() as u32]),
        )],
    );
    cbdt_face(&[strike], &[image])
}

/// The box a `w` × `h` image with bearings `x`, `y` (y up to its top)
/// draws into at 20 px from a 20 ppem strike: x right, y down.
fn boxed([w, h]: [i32; 2], [x, y]: [i32; 2]) -> [i32; 4] {
    [x, -y, x + w, -y + h]
}

/// The bearings most cases place by: x 1, y 3.
const BEARING: [i8; 2] = [1, 3];

/// A raw record of `format` (1 and 2 small metrics, 6 and 7 big) for a
/// `w` × `h` bitmap of `bits`, at [`BEARING`].
fn raw(format: u16, size: [u8; 2], bits: &[u8]) -> Vec<u8> {
    match format {
        6 | 7 => record(format, &big_metrics(size, BEARING), bits),
        _ => record(format, &small_metrics(size, BEARING), bits),
    }
}

/// A case of `A` alone: `(name, face, ask A, expect)`.
fn case(name: &'static str, file: Vec<u8>, expect: Expect) -> (&'static str, Vec<u8>, Ask, Expect) {
    (name, file, Ask::Char('A'), expect)
}

/// What a raw bitmap of `size` at [`BEARING`] covers: `coverage`.
fn covers([w, h]: [i32; 2], coverage: &[u8]) -> Expect {
    Expect::Covers(boxed([w, h], [1, 3]), coverage.to_vec())
}

/// Positive controls: raw coverage at 1, 2, 4
/// and 8 bits, byte-aligned (formats 1, 6) and bit-aligned (2, 7),
/// unpacks most significant bits first to exact coverage (2-bit at shifts
/// 6, 4, 2, 0), in the box its metrics give.
#[test]
fn raw_coverage_draws_exactly() {
    let rows = [255, 0, 255, 0, 255, 0];
    let ramp2 = [0, 85, 170, 255, 255, 170, 85, 0];
    let nibbles = [0, 255, 136, 17, 238, 119];
    let ramp4: Vec<u8> = (0..16).map(|n| n * 17).collect();
    let bytes4: Vec<u8> = (0..8).map(|n| (2 * n) << 4 | (2 * n + 1)).collect();
    check_all(vec![
        case(
            "1-bit, format 1",
            one(1, 1, 1, raw(1, [3, 2], &[0xA0, 0x40])),
            covers([3, 2], &rows),
        ),
        case(
            "1-bit, format 2",
            one(1, 1, 2, raw(2, [3, 2], &[0xA8])),
            covers([3, 2], &rows),
        ),
        case(
            "1-bit, format 6, a byte",
            one(1, 1, 6, raw(6, [8, 1], &[0b1011_0010])),
            covers([8, 1], &[255, 0, 255, 255, 0, 0, 255, 0]),
        ),
        case(
            "2-bit, format 1",
            one(2, 1, 1, raw(1, [4, 2], &[0x1B, 0xE4])),
            covers([4, 2], &ramp2),
        ),
        case(
            "2-bit, format 2",
            one(2, 1, 2, raw(2, [2, 4], &[0x1B, 0xE4])),
            covers([2, 4], &ramp2),
        ),
        case(
            "2-bit, format 7, rows run on",
            one(2, 1, 7, raw(7, [3, 2], &[0x1B, 0x90])),
            covers([3, 2], &[0, 85, 170, 255, 170, 85]),
        ),
        case(
            "4-bit, format 6",
            one(4, 1, 6, raw(6, [3, 2], &[0x0F, 0x80, 0x1E, 0x70])),
            covers([3, 2], &nibbles),
        ),
        case(
            "4-bit, format 7",
            one(4, 1, 7, raw(7, [3, 2], &[0x0F, 0x81, 0xE7])),
            covers([3, 2], &nibbles),
        ),
        case(
            "4-bit, a 16-step ramp",
            one(4, 1, 1, raw(1, [16, 1], &bytes4)),
            covers([16, 1], &ramp4),
        ),
        case(
            "8-bit, format 1",
            one(8, 1, 1, raw(1, [2, 2], &[0, 85, 170, 255])),
            covers([2, 2], &[0, 85, 170, 255]),
        ),
    ]);
}

/// A raw 8-bit record of 2 × 1 pixels of `v` at [`BEARING`].
fn two_of(v: u8) -> Vec<u8> {
    raw(1, [2, 1], &[v, v])
}

/// What [`two_of`] covers.
fn found(v: u8) -> Expect {
    covers([2, 1], &[v, v])
}

/// Index formats 4 and 5 draw what they hold
/// and nothing else, exactly as a search in halves finds it (duplicate
/// ids give the middle one, an unsorted list can miss, a glyph count past
/// the table is clamped); a glyph a sparse subtable lacks holds nothing
/// (the outline draws).
#[test]
fn sparse_index_formats_draw_and_miss_exactly() {
    let g = a();
    let image = two_of;
    let len = image(0).len() as u16;
    // Every list's range holds A and its fillers, so A is searched for.
    let format_4_strike =
        |list: &[(u16, u16)]| strike(20, 8, vec![subtable([g - 2, g + 1], 4, 1, 4, pairs(list))]);
    let format_4 =
        |list: &[(u16, u16)], images: Vec<Vec<u8>>| cbdt_face(&[format_4_strike(list)], &images);
    let metrics = big_metrics([2, 1], BEARING);
    let format_5 = |glyphs: &[u16], images: Vec<Vec<u8>>| {
        let range = [g - 1, g + 1];
        cbdt_face(
            &[strike(
                20,
                8,
                vec![subtable(range, 5, 5, 4, sparse(2, metrics, glyphs))],
            )],
            &images,
        )
    };
    // The format 4 subtable is CBLC's last bytes: its glyph count is the
    // 4 bytes before its 2 pairs.
    let huge = cbdt_face_of(
        TUFFY,
        &[format_4_strike(&[(g, 0), (0, len)])],
        &[image(40)],
        |table| {
            let at = table.len() - 12;
            table[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        },
    );
    check_all(vec![
        case(
            "format 4, one glyph, end glyph 0",
            format_4(&[(g, 0), (0, len)], vec![image(40)]),
            found(40),
        ),
        case("format 4, glyph count u32::MAX", huge, found(40)),
        case(
            "format 4, the last of three",
            format_4(
                &[(g - 2, 0), (g - 1, len), (g, 2 * len), (0, 3 * len)],
                vec![image(1), image(2), image(3)],
            ),
            found(3),
        ),
        case(
            "format 4, between two",
            format_4(
                &[(g - 1, 0), (g + 1, len), (0, 2 * len)],
                vec![image(1), image(2)],
            ),
            Expect::Outline,
        ),
        case(
            "format 4, past its one glyph",
            format_4(&[(g - 1, 0), (0, len)], vec![image(1)]),
            Expect::Outline,
        ),
        case(
            "format 4, duplicate ids: the middle",
            format_4(
                &[(g, 0), (g, len), (g + 1, 2 * len), (0, 3 * len)],
                vec![image(1), image(2), image(3)],
            ),
            found(2),
        ),
        case(
            "format 4, unsorted: missed",
            format_4(
                &[(g, 0), (g - 1, len), (g + 1, 2 * len), (0, 3 * len)],
                vec![image(1), image(2), image(3)],
            ),
            Expect::Outline,
        ),
        case(
            "format 5",
            format_5(&[g - 1, g, g + 1], vec![vec![1, 1], vec![2, 2], vec![3, 3]]),
            covers([2, 1], &[2, 2]),
        ),
        case(
            "format 5, not in its array",
            format_5(&[g - 1, g + 1], vec![vec![1, 1], vec![1, 1]]),
            Expect::Outline,
        ),
    ]);
}

/// An empty slot (equal or falling offsets in
/// formats 1, 3 and 4, a size of 0 in format 2) and an array entry whose
/// first glyph is past its last hold nothing (the outline draws).
#[test]
fn empty_slots_hold_nothing() {
    let g = a();
    let len = two_of(0).len() as u16;
    let dense = |index: u16, body: Vec<u8>| {
        cbdt_face(
            &[strike(20, 8, vec![subtable([g, g], index, 1, 4, body)])],
            &[two_of(9)],
        )
    };
    let inverted = cbdt_face(
        &[strike(
            20,
            8,
            vec![
                subtable([g - 1, g - 1], 1, 1, 4, offsets32(&[0, u32::from(len)])),
                subtable([g + 1, g], 1, 1, 4, offsets32(&[0, u32::from(len)])),
            ],
        )],
        &[two_of(9)],
    );
    let equal_4 = cbdt_face(
        &[strike(
            20,
            8,
            vec![subtable([g, g], 4, 1, 4, pairs(&[(g, len), (0, len)]))],
        )],
        &[two_of(1)],
    );
    check_all(vec![
        case(
            "format 1, equal offsets",
            dense(1, offsets32(&[0, 0])),
            Expect::Outline,
        ),
        case(
            "format 1, falling offsets",
            dense(1, offsets32(&[u32::from(len), 0])),
            Expect::Outline,
        ),
        case(
            "format 3, equal offsets",
            dense(3, offsets16(&[len, len])),
            Expect::Outline,
        ),
        case(
            "format 3, falling offsets",
            dense(3, offsets16(&[len, 0])),
            Expect::Outline,
        ),
        case(
            "format 2, a size of 0",
            dense(2, one_size(0, big_metrics([2, 1], BEARING))),
            Expect::Outline,
        ),
        case("format 4, equal offsets", equal_4, Expect::Outline),
        case("format 3", dense(3, offsets16(&[0, len])), found(9)),
        case("a first glyph past its last", inverted, Expect::Outline),
    ]);
}

/// Offsets that wrap `u32`, and counts past the table:
/// every sum is checked, so a slot past CBDT fails, counted, with no box;
/// a strike count of `u32::MAX` is clamped to the records the table has
/// room for (here the one), and 40 strikes sharing one array of 4000
/// entries cost one walk of the table in all: only the first strike (10
/// ppem) finds the glyph, in the last entry, before the budget runs out,
/// so it draws from there at twice its size, where a search with no
/// budget would choose the last strike (20 ppem, the drawn size).
#[test]
fn offsets_and_counts_past_the_table_are_bounded() {
    let g = a();
    let near = u32::MAX - 0xF;
    let image = raw(1, [2, 1], &[7, 7]);
    let metrics = big_metrics([2, 1], BEARING);
    let one_subtable = |subtable: Subtable| {
        cbdt_face(
            &[strike(20, 8, vec![subtable])],
            std::slice::from_ref(&image),
        )
    };
    let strike_count = cbdt_face_of(
        TUFFY,
        &[strike(20, 8, vec![format_1(1, image.len())])],
        std::slice::from_ref(&image),
        |table| table[4..8].copy_from_slice(&u32::MAX.to_be_bytes()),
    );
    // 4000 array entries sharing one subtable, each over glyphs 0 to A's
    // less one but the last, A's own: a search walks them all to find A.
    let shared = {
        let entries: u16 = 4000;
        let header = 8 * usize::from(entries);
        let mut array = Vec::new();
        for entry in 0..entries {
            let range = if entry + 1 == entries {
                [g, g]
            } else {
                [0, g - 1]
            };
            array.extend_from_slice(&range[0].to_be_bytes());
            array.extend_from_slice(&range[1].to_be_bytes());
            // The one subtable, after the array's entries.
            array.extend_from_slice(&(header as u32).to_be_bytes());
        }
        array.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 4]);
        array.extend_from_slice(&offsets32(&[0, image.len() as u32]));
        let strikes = 40_usize;
        let mut table = vec![0, 3, 0, 0];
        table.extend_from_slice(&(strikes as u32).to_be_bytes());
        for strike in 0..strikes {
            table.extend_from_slice(&((8 + 48 * strikes) as u32).to_be_bytes());
            table.extend_from_slice(&(array.len() as u32).to_be_bytes());
            table.extend_from_slice(&u32::from(entries).to_be_bytes());
            table.extend_from_slice(&[0; 28]);
            table.extend_from_slice(&0u16.to_be_bytes());
            table.extend_from_slice(&u16::MAX.to_be_bytes());
            let ppem = if strike + 1 == strikes { 20 } else { 10 };
            table.extend_from_slice(&[ppem, ppem, 8, 1]);
        }
        table.extend_from_slice(&array);
        let mut tables = tables_of(TUFFY);
        tables.push((*b"CBLC", table));
        let mut cbdt = vec![0, 3, 0, 0];
        cbdt.extend_from_slice(&image);
        tables.push((*b"CBDT", cbdt));
        font_file(&tables)
    };
    check_all(vec![
        case(
            "format 1, wraps",
            one_subtable(subtable([g, g], 1, 1, near, offsets32(&[0x20, 0x30]))),
            Expect::Refused,
        ),
        case(
            "format 3, wraps",
            one_subtable(subtable([g, g], 3, 1, near, offsets16(&[0x20, 0x30]))),
            Expect::Refused,
        ),
        case(
            "format 2, a size of u32::MAX",
            one_subtable(subtable([g - 1, g], 2, 1, 4, one_size(u32::MAX, metrics))),
            Expect::Refused,
        ),
        case(
            "format 4, wraps",
            one_subtable(subtable([g, g], 4, 1, near, pairs(&[(g, 0x20), (0, 0x30)]))),
            Expect::Refused,
        ),
        case(
            "format 5, a size of u32::MAX",
            one_subtable(subtable(
                [g - 1, g],
                5,
                5,
                4,
                sparse(u32::MAX, metrics, &[g - 1, g]),
            )),
            Expect::Refused,
        ),
        case(
            "a strike count of u32::MAX",
            strike_count,
            covers([2, 1], &[7, 7]),
        ),
        // Bearings and size twice the record's, from 10 ppem.
        case(
            "40 strikes sharing 4000 entries",
            shared,
            Expect::Mask(boxed([4, 2], [2, 6])),
        ),
    ]);
}

/// The 20 ppem strike of `depth` whose index subtable of format 2 holds
/// `A`'s image `bits` of `image` format, `size` bytes, its big metrics
/// 2 × 2 at [`BEARING`].
fn index_2(depth: u8, image: u16, size: u32, bits: Vec<u8>) -> Vec<u8> {
    let metrics = big_metrics([2, 2], BEARING);
    let strike = strike(
        20,
        depth,
        vec![subtable([a(), a()], 2, image, 4, one_size(size, metrics))],
    );
    cbdt_face(&[strike], &[bits])
}

/// PNG records draw by their header's size (not
/// their metrics') and their metrics' bearings (format 19's from its index
/// subtable, else 0); small metrics a strike's flags call vertical take
/// the index subtable's bearings, else 0; a length past the record, metrics
/// cut short, or a header past the bound is refused before any decode (no
/// box).
#[test]
fn png_records_draw_by_their_header() {
    let png = rgba8(4, 3, tile);
    let small = small_metrics([1, 1], BEARING);
    let big = big_metrics([1, 1], BEARING);
    let paints = |bearing: [i32; 2]| Expect::Paints(boxed([4, 3], bearing), tiles(4, 3));
    let wide = {
        let image = record(17, &small, &file(ihdr([MAX_SIDE + 1, 1], 8, 6, 0), &[]));
        cbdt_face(
            &[strike(255, 32, vec![format_1(17, image.len())])],
            &[image],
        )
    };
    check_all(vec![
        case(
            "format 17",
            one(32, 1, 17, record(17, &small, &png)),
            paints([1, 3]),
        ),
        case(
            "format 18",
            one(32, 1, 18, record(18, &big, &png)),
            paints([1, 3]),
        ),
        case(
            "format 19 under index format 1",
            one(32, 1, 19, record(19, &[], &png)),
            paints([0, 0]),
        ),
        case(
            "format 19 under index format 2",
            index_2(32, 19, (png.len() + 4) as u32, record(19, &[], &png)),
            paints([1, 3]),
        ),
        case(
            "vertical small metrics",
            one(32, 2, 17, record(17, &small, &png)),
            paints([0, 0]),
        ),
        case(
            "vertical big metrics",
            one(32, 2, 18, record(18, &big, &png)),
            paints([1, 3]),
        ),
        case(
            "vertical small metrics, coverage",
            one(8, 2, 1, raw(1, [2, 1], &[5, 6])),
            Expect::Covers(boxed([2, 1], [0, 0]), vec![5, 6]),
        ),
        case(
            "format 17, length past the table",
            one(32, 1, 17, long_png(17, &small)),
            Expect::Refused,
        ),
        case(
            "format 18, length past the table",
            one(32, 1, 18, long_png(18, &big)),
            Expect::Refused,
        ),
        case(
            "format 19, length past the table",
            one(32, 1, 19, long_png(19, &[])),
            Expect::Refused,
        ),
        case(
            "format 17, metrics cut short",
            one(32, 1, 17, small[..3].to_vec()),
            Expect::Refused,
        ),
        case(
            "format 17, 1025 wide in a 255 ppem strike",
            wide,
            Expect::Refused,
        ),
    ]);
}

/// A raw bitmap's bytes are its metrics' size; one
/// cut short is refused before any decode (no box), one longer draws its
/// first bytes (format 5 only at exactly its size).
#[test]
fn raw_records_are_sized_exactly() {
    check_all(vec![
        case(
            "format 5 under index format 2",
            index_2(8, 5, 4, vec![1, 2, 3, 4]),
            Expect::Covers(boxed([2, 2], [1, 3]), vec![1, 2, 3, 4]),
        ),
        case(
            "format 5, long",
            index_2(8, 5, 5, vec![1, 2, 3, 4, 5]),
            Expect::Refused,
        ),
        case(
            "format 5, short",
            index_2(8, 5, 3, vec![1, 2, 3]),
            Expect::Refused,
        ),
        case(
            "format 1, long",
            one(8, 1, 1, raw(1, [2, 1], &[5, 6, 7])),
            covers([2, 1], &[5, 6]),
        ),
        case(
            "format 2, long",
            one(1, 1, 2, raw(2, [3, 2], &[0xA8, 0xFF])),
            covers([3, 2], &[255, 0, 255, 0, 255, 0]),
        ),
        case(
            "format 6, long",
            one(4, 1, 6, raw(6, [1, 1], &[0xF0, 1])),
            covers([1, 1], &[255]),
        ),
        case(
            "format 7, long",
            one(2, 1, 7, raw(7, [1, 1], &[0xC0, 1])),
            covers([1, 1], &[255]),
        ),
        case(
            "format 1, short",
            one(8, 1, 1, raw(1, [2, 2], &[5, 6, 7])),
            Expect::Refused,
        ),
        case(
            "format 2, short",
            one(1, 1, 2, raw(2, [3, 3], &[0xA8])),
            Expect::Refused,
        ),
        case(
            "format 6, short",
            one(8, 1, 6, raw(6, [2, 2], &[5, 6, 7])),
            Expect::Refused,
        ),
        case(
            "format 7, short",
            one(4, 1, 7, raw(7, [3, 2], &[0x0F, 0x81])),
            Expect::Refused,
        ),
    ]);
}

/// Raw 32-bit bitmaps, image formats 3, 4, 8
/// and 9, and depths other than 1, 2, 4, 8 and 32 are refused before any
/// decode (no box); a raw bitmap with a side of 0 has no image (no box).
#[test]
fn records_kui_does_not_draw_are_refused() {
    let mut cases = Vec::new();
    for (name, format) in [
        ("raw 32-bit, format 1", 1),
        ("raw 32-bit, format 2", 2),
        ("raw 32-bit, format 6", 6),
        ("raw 32-bit, format 7", 7),
    ] {
        cases.push(case(
            name,
            one(32, 1, format, raw(format, [1, 1], &[1, 2, 3, 4])),
            Expect::Refused,
        ));
    }
    cases.push(case(
        "raw 32-bit, format 5",
        index_2(32, 5, 16, vec![0; 16]),
        Expect::Refused,
    ));
    for (name, format) in [
        ("format 3", 3),
        ("format 4", 4),
        ("composite 8", 8),
        ("composite 9", 9),
    ] {
        cases.push(case(
            name,
            one(8, 1, format, raw(1, [1, 1], &[1, 2, 3, 4])),
            Expect::Refused,
        ));
    }
    for (name, depth) in [
        ("depth 0", 0),
        ("depth 3", 3),
        ("depth 16", 16),
        ("depth 64", 64),
    ] {
        cases.push(case(
            name,
            one(depth, 1, 1, raw(1, [1, 1], &[1, 2, 3, 4])),
            Expect::Refused,
        ));
    }
    for (name, format, size, depth) in [
        ("0 wide, format 1, 1-bit", 1, [0, 3], 1),
        ("0 high, format 1, 2-bit", 1, [3, 0], 2),
        ("0 wide, format 6, 4-bit", 6, [0, 2], 4),
        ("0 high, format 6, 1-bit", 6, [2, 0], 1),
        ("0 by 0, format 2, 4-bit", 2, [0, 0], 4),
        ("0 high, format 7, 2-bit", 7, [5, 0], 2),
    ] {
        cases.push(case(
            name,
            one(depth, 1, format, raw(format, size, &[])),
            Expect::Nothing,
        ));
    }
    check_all(cases);
}

/// A PNG record of `format` with `metrics` whose length runs past the
/// table by one byte.
fn long_png(format: u16, metrics: &[u8]) -> Vec<u8> {
    let png = rgba8(2, 2, tile);
    let mut image = record(format, metrics, &png);
    let at = metrics.len();
    image[at..at + 4].copy_from_slice(&(png.len() as u32 + 1).to_be_bytes());
    image
}

/// A strike of ppem 0 holds nothing (the
/// outline draws), and beside a real strike it is passed over.
#[test]
fn a_cbdt_strike_of_ppem_0_holds_nothing() {
    let image = raw(1, [2, 1], &[5, 6]);
    let zero = |ppem| strike(ppem, 8, vec![format_1(1, image.len())]);
    check_all(vec![
        case(
            "ppem 0",
            cbdt_face(&[zero(0)], std::slice::from_ref(&image)),
            Expect::Outline,
        ),
        case(
            "ppem 0, then 20",
            cbdt_face(&[zero(0), zero(20)], std::slice::from_ref(&image)),
            covers([2, 1], &[5, 6]),
        ),
    ]);
}

/// Tuffy with `hhea`'s count of long horizontal metrics set to `count`.
fn tuffy_with_long_metrics(count: u16) -> Vec<u8> {
    let mut tables = tables_of(TUFFY);
    let hhea = &mut tables
        .iter_mut()
        .find(|(tag, _)| tag == b"hhea")
        .expect("hhea")
        .1;
    hhea[34..36].copy_from_slice(&count.to_be_bytes());
    font_file(&tables)
}

/// A face with no long horizontal metrics
/// draws its bitmap (its advance, read through read-fonts, is 0), where
/// swash's own advance read underflows.
#[test]
fn a_face_with_no_long_metrics_draws() {
    let image = raw(1, [2, 1], &[5, 6]);
    let file = cbdt_face_of(
        &tuffy_with_long_metrics(0),
        &[strike(20, 8, vec![format_1(1, image.len())])],
        &[image],
        |_| {},
    );
    check_all(vec![case(
        "numberOfHMetrics 0",
        file,
        covers([2, 1], &[5, 6]),
    )]);
}

/// The bitmap advance read through read-fonts: Tuffy's glyphs advance as
/// swash reads them; past the long metrics a glyph takes the last one's;
/// a face with none advances 0.
#[test]
fn the_bitmap_advance_is_read_fonts() {
    let tuffy = FontRef::from_index(TUFFY, 0).expect("Tuffy reads");
    let count = tuffy.metrics(&[]).glyph_count;
    for glyph in [0, a(), tuffy_glyph('W'), count - 1] {
        let swash = tuffy.glyph_metrics(&[]).scale(20.0).advance_width(glyph);
        assert_eq!(advance_of(&tuffy, glyph, 20.0), swash, "glyph {glyph}");
    }
    let one_long = tuffy_with_long_metrics(1);
    let face = FontRef::from_index(&one_long, 0).expect("it reads");
    let first = advance_of(&face, 0, 20.0);
    assert_eq!(
        advance_of(&face, a(), 20.0),
        first,
        "the last long metric's"
    );
    let none = tuffy_with_long_metrics(0);
    let face = FontRef::from_index(&none, 0).expect("it reads");
    assert_eq!(advance_of(&face, a(), 20.0), 0.0);
}

/// What one CBDT glyph decodes to at its strike's size, and where:
/// `(size, (left, top) with top y up, pixels)`.
type Decoded = ([u32; 2], [i32; 2], Vec<u8>);

/// swash's route, as the raster took it before KUI read CBDT itself:
/// `scale_color_bitmap_into` at the strike's ppem.
fn swash_decodes(file: &[u8], glyph: u16, strike: u32, ppem: u8) -> Option<Decoded> {
    let font = FontRef::from_index(file, 0)?;
    let mut context = ScaleContext::new();
    let mut scaler = context
        .builder(font)
        .size(f32::from(ppem))
        .hint(false)
        .build();
    let mut image = SwashImage::new();
    scaler
        .scale_color_bitmap_into(glyph, StrikeWith::Index(strike), &mut image)
        .then(|| {
            let placement = image.placement;
            (
                [placement.width, placement.height],
                [placement.left, placement.top],
                image.data,
            )
        })
}

/// KUI's route: [`Cblc::locate`], [`CbdtBitmap::read`], then png or
/// [`unpack`].
fn kui_decodes(file: &[u8], glyph: u16, strike: usize) -> Option<Decoded> {
    let font = FontRef::from_index(file, 0)?;
    let cblc = Cblc::of(&font)?;
    let (CbdtImage::Png(record) | CbdtImage::Coverage(record)) =
        cblc.locate(strike, glyph, &mut cblc.walk_budget())?
    else {
        return None;
    };
    let bitmap: CbdtBitmap = cblc.read(strike, record)?;
    let bytes = cblc.data(&bitmap)?;
    let mut out = Vec::new();
    let decoded = match bitmap.raw {
        None => crate::color_png::decode(bytes, &mut out) == Some(bitmap.size),
        Some(raw) => unpack(bytes, bitmap.size, raw, &mut out),
    };
    let [left, bottom] = bitmap.origin.map(i32::from);
    decoded.then(|| (bitmap.size, [left, bottom + bitmap.size[1] as i32], out))
}

/// A bitmap of `size` at `depth` bits, its pixels from a counter (every
/// value of the depth appears), packed as `format` packs it.
fn bits(format: u16, [w, h]: [u8; 2], depth: u8) -> Vec<u8> {
    let raw = RawBits {
        depth,
        bit_aligned: matches!(format, 2 | 5 | 7),
    };
    let mut bytes = vec![0_u8; raw.len([u32::from(w), u32::from(h)]) as usize];
    let depth = usize::from(depth);
    let row_bits = if raw.bit_aligned {
        usize::from(w) * depth
    } else {
        (usize::from(w) * depth).next_multiple_of(8)
    };
    for y in 0..usize::from(h) {
        for x in 0..usize::from(w) {
            let value = ((x * 7 + y * 3) % (1 << depth)) as u8;
            let bit = y * row_bits + x * depth;
            bytes[bit / 8] |= value << (8 - depth - bit % 8);
        }
    }
    bytes
}

/// The differential test, the parity oracle of KUI's CBDT reader: on
/// every CBDT fixture swash's route survives (image formats 1, 2, 5, 6, 7
/// and 17-19; index formats 1-3; small and big metrics; flags 1 and 2;
/// depths 1, 4 and 8), KUI's reader and decode give swash's size,
/// placement and pixels exactly. (2-bit coverage, sizes of 0, and index
/// formats 4 and 5 are hand-computed in the corpus instead: swash's
/// 2-bit shifts are wrong, its 0-wide unpack panics, its index format 4
/// search does not end, and it reads no format 5. Where index formats 1,
/// 2, 3 and 5 put a record is read-fonts' oracle's, in `cbdt_tests`.)
#[test]
fn kui_decodes_cbdt_as_swash_does() {
    let png = rgba8(5, 3, tile);
    let mut compared = 0;
    for flags in [1, 2] {
        for index in [1, 2, 3] {
            for (depth, formats) in [
                (1, &[1_u16, 2, 5, 6, 7][..]),
                (4, &[1, 2, 5, 6, 7]),
                (8, &[1, 2, 5, 6, 7]),
                (32, &[17, 18, 19]),
            ] {
                for &format in formats {
                    if format == 5 && index != 2 {
                        // Format 5 takes its metrics from index format 2
                        // (or 5, hand-computed).
                        continue;
                    }
                    let size = [5, 3];
                    let bearing = [-1, 6];
                    let image = match format {
                        17 => record(17, &small_metrics(size, bearing), &png),
                        18 => record(18, &big_metrics(size, bearing), &png),
                        19 => record(19, &[], &png),
                        5 => bits(5, size, depth),
                        6 | 7 => record(
                            format,
                            &big_metrics(size, bearing),
                            &bits(format, size, depth),
                        ),
                        _ => record(
                            format,
                            &small_metrics(size, bearing),
                            &bits(format, size, depth),
                        ),
                    };
                    let len = image.len() as u32;
                    // Two glyphs, A and the one after it, the same image:
                    // the second's slot is the one compared.
                    let body = match index {
                        1 => offsets32(&[0, len, 2 * len]),
                        3 => offsets16(&[0, len as u16, 2 * len as u16]),
                        _ => one_size(len, big_metrics(size, bearing)),
                    };
                    let file = cbdt_face(
                        &[Strike {
                            ppem: 20,
                            depth,
                            flags,
                            subtables: vec![subtable([a(), a() + 1], index, format, 4, body)],
                        }],
                        &[image.clone(), image],
                    );
                    let name =
                        format!("flags {flags}, index {index}, depth {depth}, format {format}");
                    let theirs = swash_decodes(&file, a() + 1, 0, 20)
                        .unwrap_or_else(|| panic!("swash draws {name}"));
                    let ours = kui_decodes(&file, a() + 1, 0)
                        .unwrap_or_else(|| panic!("KUI draws {name}"));
                    assert_eq!(ours, theirs, "{name}");
                    compared += 1;
                }
            }
        }
    }
    assert_eq!(
        compared,
        2 * (3 * 3 * 4 + 3 * 3 + 3),
        "every fixture compared"
    );
}

/// The controls: swash's own route over CBDT fixtures trips the bounds
/// KUI's route keeps: index format 4 past its first glyph does not end
/// (the corpus's "format 4, past its one glyph"), a 16-bit PNG panics,
/// and the IDAT bomb passes the memory bound or the wall clock.
#[test]
#[ignore = "a control: swash's route trips the corpus bounds"]
fn swash_s_cbdt_route_trips_the_bounds() {
    let swash_route = |file: Vec<u8>| {
        bounded(move |meter| {
            let font = FontRef::from_index(&file, 0).expect("the file reads");
            let glyph = font.charmap().map('A');
            let mut context = ScaleContext::new();
            let mut scaler = context.builder(font).size(20.0).hint(false).build();
            let mut image = SwashImage::new();
            meter.arm();
            let drawn = scaler.scale_color_bitmap_into(glyph, StrikeWith::Index(0), &mut image);
            meter.stop();
            drawn
        })
    };
    let g = a();
    let image = raw(1, [2, 1], &[5, 6]);
    let past_one = cbdt_face(
        &[strike(
            20,
            8,
            vec![subtable(
                [g - 1, g],
                4,
                1,
                4,
                pairs(&[(g - 1, 0), (0, image.len() as u16)]),
            )],
        )],
        &[image],
    );
    let ended = swash_route(past_one);
    assert!(matches!(ended, Ended::TimedOut), "format 4: {ended:?}");
    let small = small_metrics([1, 1], BEARING);
    let sixteen = one(32, 1, 17, record(17, &small, &rgba16(4, 4, |_, _| [0; 4])));
    let ended = swash_route(sixteen);
    assert!(matches!(ended, Ended::Panicked), "16 bits: {ended:?}");
    let bomb = one(
        32,
        1,
        17,
        record(
            17,
            &small,
            &file(
                ihdr([1, 1], 8, 6, 0),
                &[chunk(b"IDAT", &zlib_bomb(128 << 20))],
            ),
        ),
    );
    let ended = swash_route(bomb);
    eprintln!("swash, the IDAT bomb in CBDT: {ended:?}");
    assert!(
        match ended {
            Ended::Done { peak, .. } => peak > DRAWING,
            Ended::TimedOut => true,
            Ended::Panicked => false,
        },
        "the IDAT bomb: {ended:?}"
    );
}

/// Noto Color Emoji, when `KUI_NOTO_COLOR_EMOJI` names its file (nothing
/// is downloaded): every glyph of every strike that either route draws
/// decodes through KUI's route as through swash's, size, placement and
/// pixels.
#[test]
#[ignore = "local: needs KUI_NOTO_COLOR_EMOJI, a path to Noto Color Emoji"]
fn noto_color_emoji_decodes_as_swash_decodes_it() {
    let Some(path) = std::env::var_os("KUI_NOTO_COLOR_EMOJI") else {
        eprintln!("KUI_NOTO_COLOR_EMOJI is not set: nothing to compare");
        return;
    };
    let file = std::fs::read(&path).expect("the font file reads");
    let font = FontRef::from_index(&file, 0).expect("a font");
    let cblc = Cblc::of(&font).expect("CBLC and CBDT");
    let count = font.metrics(&[]).glyph_count;
    let mut compared = 0_u32;
    for strike in 0..cblc.strike_count() {
        let (ppem, ..) = cblc.strike(strike).expect("a strike");
        let Ok(ppem) = u8::try_from(ppem) else {
            continue;
        };
        for glyph in 0..count {
            let ours = kui_decodes(&file, glyph, strike);
            let theirs = swash_decodes(&file, glyph, strike as u32, ppem);
            if ours.is_none() && theirs.is_none() {
                continue;
            }
            assert_eq!(ours, theirs, "strike {strike}, glyph {glyph}");
            compared += 1;
        }
    }
    eprintln!("Noto Color Emoji: {compared} glyphs compared");
    assert!(compared > 0, "no glyph compared");
}

/// A large colour glyph's buffers are given back: after a 1024 px image
/// is drawn, drawing a small glyph leaves the decoded image and the image
/// drawn into at most [`KEEP_IMAGE_BYTES`].
#[test]
fn a_large_colour_glyph_s_buffers_are_given_back() {
    let side = MAX_SIDE;
    let big = rgba8_runs(side, side, tile);
    let small = rgba8(4, 3, tile);
    let images = vec![record(19, &[], &big), record(19, &[], &small)];
    let len = [images[0].len() as u32, images[1].len() as u32];
    let g = a();
    let strike = Strike {
        ppem: 255,
        depth: 32,
        flags: 1,
        subtables: vec![subtable(
            [g, g + 1],
            1,
            19,
            4,
            offsets32(&[0, len[0], len[0] + len[1]]),
        )],
    };
    let (shaped, font) = shaped_face(cbdt_face(&[strike], &images));
    let key = |glyph: u16, size: f32| {
        let mut key = shaped.cache_key(font.0.id());
        key.glyph_id = glyph;
        key.font_size_bits = size.to_bits();
        key
    };
    let mut rasterizer = GlyphRasterizer::new();
    let mut out = RasterImage::new();
    // 1024 px from a 255 ppem strike: the box is 1024 × 1024.
    assert_eq!(
        rasterizer.rasterize(&font, key(g, 255.0), &mut out),
        Ok(true)
    );
    assert_eq!(out.size(), [MAX_SIDE, MAX_SIDE]);
    assert!(out.0.data.capacity() > KEEP_IMAGE_BYTES);
    assert!(
        rasterizer.color.decoded.capacity() <= KEEP_IMAGE_BYTES,
        "given back once drawn"
    );
    assert_eq!(
        rasterizer.rasterize(&font, key(g + 1, 255.0), &mut out),
        Ok(true)
    );
    assert!(
        out.0.data.capacity() <= KEEP_IMAGE_BYTES,
        "{}",
        out.0.data.capacity()
    );
    assert_eq!(out.size(), [4, 3]);
}

/// `ink_box` measures a colour outline (a COLR glyph) by drawing it into
/// the rasterizer's own image, and gives back what that image holds past
/// [`KEEP_IMAGE_BYTES`] once the box is read: measured at 1000 px, a box
/// whose RGBA is past that, the image keeps at most that before any other
/// glyph is measured.
#[test]
fn a_colour_outline_s_box_gives_its_image_back() {
    let (shaped, font) = shaped_face(super::color_tests::tuffy_with_colr());
    let [tag, word, ..] = shaped.to_bits();
    let mut key = shaped.cache_key(font.0.id());
    key.font_size_bits = 1000.0f32.to_bits();
    let key = crate::GlyphKey::of(tag, (word >> 16) as u16, &key);
    let mut rasterizer = GlyphRasterizer::new();
    let [left, top, right, bottom] = rasterizer.ink_box(&font, key).expect("a box");
    // The image drawn into is the box's size, so a box past the kept size
    // grew it past that.
    let drawn = (right - left) as usize * (bottom - top) as usize * 4;
    assert!(
        drawn > KEEP_IMAGE_BYTES,
        "anchor: a hero size's RGBA, {drawn} bytes"
    );
    assert!(
        rasterizer.image.0.data.capacity() <= KEEP_IMAGE_BYTES,
        "{}",
        rasterizer.image.0.data.capacity()
    );
}

/// As [`a_colour_outline_s_box_gives_its_image_back`], for a bitmap
/// face's glyph that no strike holds: `ink_box` measures its outline by
/// drawing it, and gives back what the image holds past
/// [`KEEP_IMAGE_BYTES`] once the box is read.
#[test]
fn a_bitmap_face_s_outline_box_gives_its_image_back() {
    // The one strike holds `B`: `A` is drawn from its outline.
    let (shaped, font) = shaped_face(cbdt_png_face('B', &rgba8(4, 3, tile)));
    let [tag, word, ..] = shaped.to_bits();
    let mut key = shaped.cache_key(font.0.id());
    key.font_size_bits = 1000.0f32.to_bits();
    let key = crate::GlyphKey::of(tag, (word >> 16) as u16, &key);
    let mut rasterizer = GlyphRasterizer::new();
    assert_eq!(
        rasterizer.color.class(&font),
        ColorClass::Bitmap,
        "anchor: a bitmap face"
    );
    let [left, top, right, bottom] = rasterizer.ink_box(&font, key).expect("a box");
    // At least a byte a pixel, in an image of the box's size.
    let drawn = (right - left) as usize * (bottom - top) as usize;
    assert!(
        drawn > KEEP_IMAGE_BYTES,
        "anchor: a hero size's outline, {drawn} pixels"
    );
    assert!(
        rasterizer.image.0.data.capacity() <= KEEP_IMAGE_BYTES,
        "{}",
        rasterizer.image.0.data.capacity()
    );
}

/// A pass gives its image back (F-872): an engine's box pass over a new
/// shape ([`crate::glyph_bounds::GlyphBounds::ink_of`]) and its
/// underline's cut pass, which measures each box it does not hold, each
/// leave the image colour glyphs are measured in at most
/// [`KEEP_IMAGE_BYTES`], over a colour face's glyphs at 1000 px. A COLR
/// face, whose glyphs are all drawn to be measured (its `A` in colour),
/// and a bitmap face whose one strike holds `B`, so its `A` is drawn from
/// its outline and its `B` is placed from the strike.
#[test]
fn a_colour_face_s_passes_give_their_image_back() {
    let bitmap = cbdt_png_face('B', &rgba8(4, 3, tile));
    for (name, file, texel) in [
        ("COLR", super::color_tests::tuffy_with_colr(), 4),
        ("CBDT", bitmap, 1),
    ] {
        let library = crate::library::tests::bundled()
            .font_data(file)
            .default_family("Tuffy")
            .build();
        let mut engine = crate::TextEngine::new(&library);
        let style = engine.style(&crate::TextStyle::default().font_size(1000.0).underline());
        let shaped = engine.shape("AB", style, None, 1.0).expect("a shape");
        assert!(shaped.ink().is_some(), "{name}: anchor: ink");
        let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
        let font = engine.font_of(key).expect("its face").clone();
        // The image `A` is drawn into is its box's size, at least `texel`
        // bytes a pixel: past the kept size.
        let [left, top, right, bottom] = GlyphRasterizer::new().ink_box(&font, key).expect("a box");
        let drawn = (right - left) as usize * (bottom - top) as usize * texel;
        assert!(
            drawn > KEEP_IMAGE_BYTES,
            "{name}: anchor: a hero size's image, {drawn} bytes"
        );
        let (held, room) = engine.glyph_boxes_room();
        assert_eq!(held, 2, "{name}: anchor: the box pass measured both");
        assert!(room <= KEEP_IMAGE_BYTES, "{name}: the box pass kept {room}");

        // The cut pass, on boxes started again: it measures both itself.
        engine.forget_glyph_bounds();
        let cuts = engine.cut_passes();
        let decorated = engine.decorated("AB", style, None, 1.0, None);
        assert!(decorated.expect("decorated").underline.is_some());
        assert_eq!(engine.cut_passes(), cuts + 1, "{name}: anchor: a cut pass");
        let (held, room) = engine.glyph_boxes_room();
        assert_eq!(held, 2, "{name}: anchor: the cut pass measured both");
        assert!(room <= KEEP_IMAGE_BYTES, "{name}: the cut pass kept {room}");
    }
}

/// `file`'s `A` shaped at 20 px in a library of the bundled faces and
/// `file` (as Tuffy, the default family), and its face.
fn shaped_face(file: Vec<u8>) -> (crate::GlyphKey, RasterFont) {
    let library = crate::library::tests::bundled()
        .font_data(file)
        .default_family("Tuffy")
        .build();
    let mut engine = crate::TextEngine::new(&library);
    let shaped = engine
        .shape_style("A", &crate::TextStyle::default().font_size(20.0), None, 1.0)
        .clone();
    let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
    (key, engine.font_of(key).expect("the face").clone())
}

/// F-772's decode-free box: a warm rasterizer measures a CBDT glyph (raw
/// coverage or PNG, at its strike's size and scaled) with no allocation,
/// and the box is the one it draws into.
#[test]
fn a_cbdt_box_allocates_nothing_warm() {
    let png = record(17, &small_metrics([1, 1], BEARING), &rgba8(4, 3, tile));
    for (name, file) in [
        ("raw coverage", one(8, 1, 1, raw(1, [2, 1], &[5, 6]))),
        ("a PNG", one(32, 1, 17, png)),
    ] {
        let (shaped, font) = shaped_face(file);
        let [tag, word, ..] = shaped.to_bits();
        let key = |size: f32| {
            let mut key = shaped.cache_key(font.0.id());
            key.font_size_bits = size.to_bits();
            crate::GlyphKey::of(tag, (word >> 16) as u16, &key)
        };
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        for size in [20.0, 13.0, 40.0] {
            rasterizer.ink_box(&font, key(size));
            let before = crate::glyph_bounds::tests::allocations();
            let ink = rasterizer.ink_box(&font, key(size));
            let after = crate::glyph_bounds::tests::allocations();
            assert_eq!(after - before, 0, "{name} at {size} px");
            assert_eq!(
                rasterizer.rasterize_key(&font, key(size), &mut out),
                Ok(true),
                "{name}"
            );
            assert_eq!(ink, box_of(out.0.placement), "{name} at {size} px");
        }
    }
}
