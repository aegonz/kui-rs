//! F-772 M-7: a seeded mutation fuzz over KUI's colour bitmap readers
//! (sbix, CBLC and CBDT) and its PNG decode, through
//! [`super::color_corpus`]'s bounded harness.
//!
//! Each seed is a face (Tuffy with colour tables) or a PNG that draws.
//! Each case mutates a seed: a face's colour tables byte by byte (bits,
//! bytes, 16 and 32-bit fields set to edge values, cuts, deletions,
//! copies) and, an eighth of the time, a colour table's offset or length
//! in the face's table directory; a PNG at three levels, its rows before
//! they are compressed (filter bytes, samples), a chunk's data or tag
//! with its length and CRC made right again (so png reads past its CRC
//! check), and its raw bytes. Any
//! outcome is allowed but these: a panic, a hang (the harness's wall
//! bound), more CPU than [`CPU`] or a peak past [`DRAWING`], and a drawn
//! glyph whose raster and ink box disagree, or whose image is not its
//! box's size; a decode that says a size and holds another, or that
//! fails and holds bytes. Every eighth case runs twice and must give the
//! same result.
//!
//! The cases are seeded: a failure names its seed, case and mutations,
//! and `KUI_FUZZ_SEED` and `KUI_FUZZ_CASES` (cases a seed) rerun or widen
//! it; the ignored test runs 20,000 cases a seed.
//!
//! Its broken copies, each failing `colour_readers_survive_mutated_faces`
//! or `png_decode_survives_mutated_pngs`: a 16-bit table read with no
//! bounds check (`u16_at`), an sbix record's byte range sliced unchecked
//! (`Sbix::record`), and the `PLTE` guard dropped
//! (png 0.18.1 panics on a palette whose length is not a multiple of 3).
//! `unpack`'s own length check is not one: the CBDT reader sizes a raw
//! record by its metrics first, so no mutated face reaches it short
//! (`cbdt_tests` holds it).

use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};

use super::color_corpus::{
    Ask, CPU, DRAWING, Ended, Glyph, bounded, chunk, ihdr, run, scanlines, zlib_runs, zlib_stored,
};
use super::color_tests::{font_file, tables_of, tuffy_glyph};
use super::*;
use crate::color_glyph::MAX_SIDE;
use crate::color_glyph::cbdt_tests::{
    big_metrics, cblc, offsets16, offsets32, one_size, pairs, record as cbdt_record, small_metrics,
    sparse, strike, subtable,
};
use crate::color_glyph::tests::{record as sbix_record, table_of};
use crate::library::tests::TUFFY;

/// The seed the cases start from, unless `KUI_FUZZ_SEED` names one.
const SEED: u64 = 0x6b75_695f_6d37_0001;

/// Cases a face seed in the default run (a PNG seed runs four times as
/// many), unless `KUI_FUZZ_CASES` names a count: about a second in all.
const CASES: usize = 256;

/// Cases a seed in the ignored long run: a few minutes.
const LONG_CASES: usize = 20_000;

/// SplitMix64: a small, seeded generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `n` (0 when `n` is 0).
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    /// An offset into `len` bytes: half the time in its first 64, where
    /// the headers are.
    fn offset(&mut self, len: usize) -> usize {
        if self.next() & 1 == 0 {
            self.below(len.min(64))
        } else {
            self.below(len)
        }
    }
}

/// Edge values for a field of `len`-byte data.
fn edges(len: usize) -> [u32; 8] {
    let len = len as u32;
    [
        0,
        1,
        0x7f,
        0xff,
        0x7fff,
        0xffff,
        0xffff_ffff,
        len.wrapping_add(1),
    ]
}

/// Mutate `bytes` once, noting what was done in `log`.
fn mutate(rng: &mut Rng, bytes: &mut Vec<u8>, log: &mut String) {
    let len = bytes.len();
    match rng.below(8) {
        0 if len > 0 => {
            let at = rng.offset(len);
            let bit = rng.below(8);
            bytes[at] ^= 1 << bit;
            let _ = write!(log, " flip {at}.{bit}");
        }
        1 if len > 0 => {
            let at = rng.offset(len);
            let value = edges(len)[rng.below(8)] as u8;
            bytes[at] = value;
            let _ = write!(log, " u8 {at}={value}");
        }
        2 if len >= 2 => {
            let at = rng.offset(len - 1);
            let value = edges(len)[rng.below(8)] as u16;
            bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
            let _ = write!(log, " u16 {at}={value}");
        }
        3 if len >= 4 => {
            let at = rng.offset(len - 3);
            let value = edges(len)[rng.below(8)];
            bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
            let _ = write!(log, " u32 {at}={value}");
        }
        4 => {
            let at = rng.below(len + 1);
            bytes.truncate(at);
            let _ = write!(log, " cut {at}");
        }
        5 if len > 0 => {
            let at = rng.offset(len);
            let end = (at + 1 + rng.below(16)).min(len);
            bytes.drain(at..end);
            let _ = write!(log, " del {at}..{end}");
        }
        6 if len > 0 => {
            let at = rng.offset(len);
            let end = (at + 1 + rng.below(16)).min(len);
            let copy = bytes[at..end].to_vec();
            let to = rng.below(len + 1);
            bytes.splice(to..to, copy);
            let _ = write!(log, " copy {at}..{end}@{to}");
        }
        _ => {
            let at = rng.below(len + 1);
            let random: Vec<u8> = (0..=rng.below(8)).map(|_| rng.next() as u8).collect();
            let _ = write!(log, " put {at}+{}", random.len());
            bytes.splice(at..at, random);
        }
    }
}

/// Mutate a colour table's record (one of `tags`) in `file`'s table
/// directory: its offset or its length set to an edge value, or one bit
/// of it flipped.
fn mutate_directory(rng: &mut Rng, file: &mut [u8], tags: &[[u8; 4]], log: &mut String) {
    let count = usize::from(u16::from_be_bytes([file[4], file[5]]));
    let records: Vec<usize> = (0..count)
        .map(|n| 12 + 16 * n)
        .filter(|&at| tags.iter().any(|tag| file[at..at + 4] == tag[..]))
        .collect();
    let Some(&record) = records.get(rng.below(records.len())) else {
        return;
    };
    let (field, name) = if rng.next() & 1 == 0 {
        (record + 8, "offset")
    } else {
        (record + 12, "length")
    };
    let old = u32::from_be_bytes([
        file[field],
        file[field + 1],
        file[field + 2],
        file[field + 3],
    ]);
    let value = if rng.next() & 1 == 0 {
        edges(file.len())[rng.below(8)]
    } else {
        old ^ (1 << rng.below(32))
    };
    file[field..field + 4].copy_from_slice(&value.to_be_bytes());
    let tag = String::from_utf8_lossy(&file[record..record + 4]).into_owned();
    let _ = write!(log, " dir {tag}.{name}={value}");
}

/// The seed case `case` of seed `at` mutates from, under base `seed`:
/// mixed first, so neighbouring base seeds share no cases.
fn case_seed(seed: u64, at: usize, case: usize) -> u64 {
    Rng(seed).next() ^ ((at as u64) << 48) ^ case as u64
}

// ---- Faces ----

/// A face seed: its colour tables and the glyph asked.
struct FaceSeed {
    name: &'static str,
    tables: Vec<([u8; 4], Vec<u8>)>,
    ask: char,
}

impl FaceSeed {
    /// Tuffy with `tables`.
    fn file(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut all = tables_of(TUFFY);
        all.extend(tables.iter().cloned());
        font_file(&all)
    }
}

/// A short sbix table of one 20 ppem strike: `records` by character, the
/// glyphs before the last one's without (`maxp` counts more: a short
/// table is read as far as it goes).
fn sbix(records: &[(char, Vec<u8>)]) -> Vec<u8> {
    let last = records
        .iter()
        .map(|(ch, _)| tuffy_glyph(*ch))
        .max()
        .unwrap_or(0);
    let mut by_glyph = vec![Vec::new(); usize::from(last) + 1];
    for (ch, record) in records {
        by_glyph[usize::from(tuffy_glyph(*ch))].clone_from(record);
    }
    table_of(&by_glyph)
}

/// A texel of a small test image.
fn texel(x: u32, y: u32) -> [u8; 4] {
    [
        (x * 60) as u8,
        (y * 70) as u8,
        180,
        200 + (x as u8 & 1) * 55,
    ]
}

/// An 8-bit RGBA PNG of `w` × `h` [`texel`]s, stored.
fn rgba(w: u32, h: u32) -> Vec<u8> {
    super::color_corpus::rgba8(w, h, texel)
}

/// CBLC and CBDT of one 20 ppem strike of `depth` over `A`: its index
/// subtable of `index` format (1 to 5) over a record of `image` format.
fn cbdt(depth: u8, index: u16, image: u16, record: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let g = tuffy_glyph('A');
    let len = record.len();
    let metrics = big_metrics([4, 2], [1, 3]);
    let table = match index {
        1 => subtable([g, g], 1, image, 4, offsets32(&[0, len as u32])),
        2 => subtable([g, g], 2, image, 4, one_size(len as u32, metrics)),
        3 => subtable([g, g], 3, image, 4, offsets16(&[0, len as u16])),
        4 => subtable(
            [g - 2, g + 1],
            4,
            image,
            4,
            pairs(&[(g, 0), (0, len as u16)]),
        ),
        _ => subtable(
            [g - 1, g + 1],
            5,
            image,
            4,
            sparse(len as u32, metrics, &[g]),
        ),
    };
    let mut data = vec![0, 3, 0, 0];
    data.extend_from_slice(record);
    vec![
        (*b"CBLC", cblc(&[strike(20, depth, vec![table])])),
        (*b"CBDT", data),
    ]
}

/// The face seeds: each draws `A` (or `B`, a `dupe` of it) from its
/// bitmap strike unmutated.
fn face_seeds() -> Vec<FaceSeed> {
    let png = rgba(4, 3);
    let ramp: Vec<u8> = (0..8).map(|n| n * 32).collect();
    let sbix_seed = |name, records: &[(char, Vec<u8>)], ask| FaceSeed {
        name,
        tables: vec![(*b"sbix", sbix(records))],
        ask,
    };
    let dupe = tuffy_glyph('A').to_be_bytes();
    vec![
        sbix_seed(
            "sbix png",
            &[('A', sbix_record([0, 0], b"png ", &png))],
            'A',
        ),
        sbix_seed(
            "sbix png at an origin",
            &[('A', sbix_record([2, -3], b"png ", &rgba(6, 5)))],
            'A',
        ),
        sbix_seed(
            "sbix dupe",
            &[
                ('A', sbix_record([0, 0], b"png ", &png)),
                ('B', sbix_record([0, 0], b"dupe", &dupe)),
            ],
            'B',
        ),
        sbix_seed(
            "sbix flip",
            &[
                ('A', sbix_record([0, 0], b"png ", &png)),
                ('B', sbix_record([0, 0], b"flip", &dupe)),
            ],
            'B',
        ),
        FaceSeed {
            name: "cbdt raw 8-bit, index 1",
            tables: cbdt(
                8,
                1,
                1,
                &cbdt_record(1, &small_metrics([4, 2], [1, 3]), &ramp),
            ),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt raw 2-bit bit-aligned, index 3",
            tables: cbdt(
                2,
                3,
                7,
                &cbdt_record(7, &big_metrics([4, 2], [1, 3]), &[0b0001_1011, 0b1110_0100]),
            ),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt raw 1-bit bit-aligned small, index 1",
            tables: cbdt(
                1,
                1,
                2,
                &cbdt_record(2, &small_metrics([4, 2], [1, 3]), &[0b1010_0101]),
            ),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt raw 4-bit byte-aligned big, index 3",
            tables: cbdt(
                4,
                3,
                6,
                &cbdt_record(6, &big_metrics([4, 2], [1, 3]), &[0x01, 0x23, 0x45, 0x67]),
            ),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt raw 8-bit, index 2",
            tables: cbdt(8, 2, 5, &ramp),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt raw 8-bit, index 5",
            tables: cbdt(8, 5, 5, &ramp),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt png 17, index 4",
            tables: cbdt(
                32,
                4,
                17,
                &cbdt_record(17, &small_metrics([1, 1], [0, 0]), &png),
            ),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt png 19, index 2",
            tables: cbdt(32, 2, 19, &cbdt_record(19, &[], &rgba(4, 2))),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt png 19, index 5",
            tables: cbdt(32, 5, 19, &cbdt_record(19, &[], &rgba(4, 2))),
            ask: 'A',
        },
        FaceSeed {
            name: "cbdt png 18, index 1",
            tables: cbdt(
                32,
                1,
                18,
                &cbdt_record(18, &big_metrics([1, 1], [0, 0]), &png),
            ),
            ask: 'A',
        },
    ]
}

/// What is wrong with a face case's outcome, if anything.
fn face_wrong(ended: &Ended<Glyph>) -> Option<String> {
    let Ended::Done { value, peak, cpu } = ended else {
        return Some(format!("{ended:?}"));
    };
    if *peak > DRAWING {
        return Some(format!("peak {peak} B"));
    }
    if let Some(cpu) = cpu.filter(|&cpu| cpu > CPU) {
        return Some(format!("{cpu:?} of CPU"));
    }
    let area = |placed: [i32; 4]| {
        ((placed[2] - placed[0]).unsigned_abs() * (placed[3] - placed[1]).unsigned_abs()) as usize
    };
    let held = match value.answer {
        Ok(true) => value.placed.is_some_and(|placed| {
            value.ink == value.placed
                && if value.colour {
                    value.texels.len() == area(placed)
                } else {
                    value.strike.is_none() || value.coverage.len() == area(placed)
                }
        }),
        Ok(false) => value.placed.is_none() && value.ink.is_none(),
        Err(ColorFailed) => true,
    };
    (!held).then(|| format!("{value:?}"))
}

/// Run `cases` mutants of every face seed from `seed`; what went wrong,
/// by seed, case and mutations.
fn fuzz_faces(seed: u64, cases: usize) -> Vec<String> {
    let mut wrong = Vec::new();
    for (at, face) in face_seeds().into_iter().enumerate() {
        let drawn = run(FaceSeed::file(&face.tables), Ask::Char(face.ask));
        let control = matches!(
            &drawn,
            Ended::Done { value, .. } if value.answer == Ok(true) && value.strike.is_some()
        );
        assert!(control, "{}: the seed draws a bitmap: {drawn:?}", face.name);
        let tags: Vec<[u8; 4]> = face.tables.iter().map(|(tag, _)| *tag).collect();
        for case in 0..cases {
            let mut rng = Rng(case_seed(seed, at, case));
            let mut tables = face.tables.clone();
            let mut log = String::new();
            for _ in 0..=rng.below(4) {
                let table = rng.below(tables.len());
                let _ = write!(log, " [{}]", String::from_utf8_lossy(&tables[table].0));
                mutate(&mut rng, &mut tables[table].1, &mut log);
            }
            let mut file = FaceSeed::file(&tables);
            if rng.below(8) == 0 {
                mutate_directory(&mut rng, &mut file, &tags, &mut log);
            }
            let ended = run(file.clone(), Ask::Char(face.ask));
            let mut problem = face_wrong(&ended);
            if problem.is_none() && case % 8 == 0 {
                let again = run(file, Ask::Char(face.ask));
                let same = match (&ended, &again) {
                    (Ended::Done { value, .. }, Ended::Done { value: other, .. }) => value == other,
                    _ => false,
                };
                if !same {
                    problem = Some(format!("not the same twice: {ended:?} then {again:?}"));
                }
            }
            if let Some(problem) = problem {
                wrong.push(format!(
                    "{} case {case} (KUI_FUZZ_SEED={seed:#x}):{log}: {problem}",
                    face.name
                ));
            }
        }
    }
    wrong
}

// ---- PNGs ----

/// A PNG seed: its header and chunks, its image data as rows before they
/// are filtered and compressed.
#[derive(Clone)]
struct PngSeed {
    name: &'static str,
    /// Width, height, depth, colour type, interlace.
    header: ([u32; 2], u8, u8, u8),
    /// The chunks before the image data: tag and data.
    before: Vec<([u8; 4], Vec<u8>)>,
    /// Scanlines: each row's filter byte, then its packed samples.
    rows: Vec<u8>,
    /// Its image data compressed with fixed Huffman codes, not stored.
    runs: bool,
}

impl PngSeed {
    /// Its chunks, the image data compressed: tag and data, `IHDR` first,
    /// `IEND` last.
    fn chunks(&self) -> Vec<([u8; 4], Vec<u8>)> {
        let ([w, h], depth, colour, interlace) = self.header;
        let header = ihdr([w, h], depth, colour, interlace);
        let mut chunks = vec![(*b"IHDR", header[8..header.len() - 4].to_vec())];
        chunks.extend(self.before.iter().cloned());
        let data = if self.runs {
            zlib_runs(&self.rows)
        } else {
            zlib_stored(&self.rows)
        };
        chunks.push((*b"IDAT", data));
        chunks.push((*b"IEND", Vec::new()));
        chunks
    }
}

/// A PNG file of `chunks`, each with its length and CRC.
fn png_file(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    for (tag, data) in chunks {
        bytes.extend_from_slice(&chunk(tag, data));
    }
    bytes
}

/// The PNG seeds: each decodes unmutated.
fn png_seeds() -> Vec<PngSeed> {
    let texel_rows: Vec<Vec<u8>> = (0..3)
        .map(|y| (0..4).flat_map(|x| texel(x, y)).collect())
        .collect();
    let mut filtered = scanlines(&texel_rows);
    // Sub and Paeth filters on the rows after the first.
    for (row, filter) in [(1, 1), (2, 4)] {
        filtered[row * 17] = filter;
    }
    let opaque_rows: Vec<Vec<u8>> = (0..2)
        .map(|y| (0..3).flat_map(|x| texel(x, y)[..3].to_vec()).collect())
        .collect();
    vec![
        PngSeed {
            name: "rgba 8-bit, filtered",
            header: ([4, 3], 8, 6, 0),
            before: Vec::new(),
            rows: filtered.clone(),
            runs: false,
        },
        PngSeed {
            name: "rgba 8-bit, fixed codes",
            header: ([4, 3], 8, 6, 0),
            before: Vec::new(),
            rows: filtered,
            runs: true,
        },
        PngSeed {
            name: "rgb 8-bit with tRNS",
            header: ([3, 2], 8, 2, 0),
            before: vec![(*b"tRNS", vec![0, 0, 0, 60, 0, 180])],
            rows: scanlines(&opaque_rows),
            runs: false,
        },
        PngSeed {
            name: "rgba 8-bit, interlaced",
            header: ([2, 2], 8, 6, 1),
            before: Vec::new(),
            // Adam7 on 2 x 2: (0, 0) in pass 1, (1, 0) in pass 6, the
            // second row in pass 7.
            rows: scanlines(&[
                texel(0, 0).to_vec(),
                texel(1, 0).to_vec(),
                [texel(0, 1), texel(1, 1)].concat(),
            ]),
            runs: false,
        },
        PngSeed {
            name: "rgba 8-bit apng, with eXIf and an unknown chunk",
            header: ([4, 3], 8, 6, 0),
            before: vec![
                // One frame, played forever; its control is the image's.
                (*b"acTL", vec![0, 0, 0, 1, 0, 0, 0, 0]),
                (
                    *b"fcTL",
                    [
                        &[0, 0, 0, 0][..],
                        &4_u32.to_be_bytes(),
                        &3_u32.to_be_bytes(),
                        &[0; 8],
                        &[0, 1, 0, 1, 0, 0],
                    ]
                    .concat(),
                ),
                (*b"eXIf", b"MM\0*\0\0\0\x08\0\0".to_vec()),
                (*b"teSt", vec![1, 2, 3]),
            ],
            rows: scanlines(&texel_rows),
            runs: true,
        },
        PngSeed {
            name: "grey and alpha 16-bit",
            header: ([2, 2], 16, 4, 0),
            before: Vec::new(),
            rows: scanlines(&[
                vec![1, 2, 3, 4, 5, 6, 7, 8],
                vec![9, 10, 11, 12, 13, 14, 15, 16],
            ]),
            runs: false,
        },
        PngSeed {
            name: "grey 1-bit",
            header: ([9, 2], 1, 0, 0),
            before: Vec::new(),
            rows: scanlines(&[vec![0b1010_1010, 0b1000_0000], vec![0b0101_0101, 0]]),
            runs: false,
        },
        PngSeed {
            name: "palette 2-bit with tRNS",
            header: ([4, 2], 2, 3, 0),
            before: vec![
                (*b"PLTE", vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9]),
                (*b"tRNS", vec![128, 255]),
            ],
            rows: scanlines(&[vec![0b0001_1011], vec![0b1110_0100]]),
            runs: false,
        },
    ]
}

/// What a decode gives: the size it says, and the bytes it holds (their
/// length, and a hash of them).
type Decoded = (Option<[u32; 2]>, usize, u64);

/// What is wrong with a decode's outcome, if anything.
fn png_wrong(ended: &Ended<Decoded>) -> Option<String> {
    let Ended::Done { value, peak, cpu } = ended else {
        return Some(format!("{ended:?}"));
    };
    if *peak > DRAWING {
        return Some(format!("peak {peak} B"));
    }
    if let Some(cpu) = cpu.filter(|&cpu| cpu > CPU) {
        return Some(format!("{cpu:?} of CPU"));
    }
    let held = match *value {
        (Some([w, h]), len, _) => {
            (1..=MAX_SIDE).contains(&w)
                && (1..=MAX_SIDE).contains(&h)
                && len == (w * h * 4) as usize
        }
        (None, len, _) => len == 0,
    };
    (!held).then(|| format!("{value:?}"))
}

/// Decode `png` on a thread of its own, bounded.
fn decode(png: Vec<u8>) -> Ended<Decoded> {
    bounded(move |meter| {
        let mut out = Vec::new();
        meter.arm();
        let size = crate::color_png::decode(&png, &mut out);
        meter.stop();
        let mut hasher = DefaultHasher::new();
        out.hash(&mut hasher);
        (size, out.len(), hasher.finish())
    })
}

/// The tags a level 2 mutation gives a chunk: the critical ones, the
/// animation ones, and ancillary ones png reads.
const TAGS: [&[u8; 4]; 12] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"acTL", b"fcTL", b"fdAT", b"eXIf", b"gAMA",
    b"iCCP", b"zTXt",
];

/// Run `cases` mutants of every PNG seed from `seed`; what went wrong.
fn fuzz_pngs(seed: u64, cases: usize) -> Vec<String> {
    let mut wrong = Vec::new();
    for (at, png) in png_seeds().into_iter().enumerate() {
        let decoded = decode(png_file(&png.chunks()));
        let control = matches!(
            &decoded,
            Ended::Done {
                value: (Some(_), _, _),
                ..
            }
        );
        assert!(control, "{}: the seed decodes: {decoded:?}", png.name);
        for case in 0..cases {
            let mut rng = Rng(case_seed(seed, at, case) ^ (1 << 40));
            let mut log = String::new();
            let mut mutant = png.clone();
            // Level 1: the rows, before they are compressed.
            if rng.below(3) == 0 {
                log.push_str(" [rows]");
                mutate(&mut rng, &mut mutant.rows, &mut log);
            }
            let mut chunks = mutant.chunks();
            // Level 2: a chunk's data or tag, its length and CRC right; or
            // a chunk dropped or copied.
            for _ in 0..rng.below(3) {
                let at = rng.below(chunks.len());
                match rng.below(7) {
                    0 => {
                        let _ = write!(log, " drop {at}");
                        chunks.remove(at);
                    }
                    1 => {
                        let copy = chunks[at].clone();
                        let to = rng.below(chunks.len() + 1);
                        let _ = write!(log, " copy {at}@{to}");
                        chunks.insert(to, copy);
                    }
                    2 => {
                        let tag = *TAGS[rng.below(TAGS.len())];
                        let _ = write!(log, " tag {at}={}", String::from_utf8_lossy(&tag));
                        chunks[at].0 = tag;
                    }
                    _ => {
                        let _ = write!(log, " [{}]", String::from_utf8_lossy(&chunks[at].0));
                        mutate(&mut rng, &mut chunks[at].1, &mut log);
                    }
                }
                if chunks.is_empty() {
                    break;
                }
            }
            let mut bytes = png_file(&chunks);
            // Level 3: the file's raw bytes (its CRCs no longer right).
            if rng.below(4) == 0 {
                log.push_str(" [raw]");
                mutate(&mut rng, &mut bytes, &mut log);
            }
            let ended = decode(bytes.clone());
            let mut problem = png_wrong(&ended);
            if problem.is_none() && case % 8 == 0 {
                let again = decode(bytes);
                let same = match (&ended, &again) {
                    (Ended::Done { value, .. }, Ended::Done { value: other, .. }) => value == other,
                    _ => false,
                };
                if !same {
                    problem = Some(format!("not the same twice: {ended:?} then {again:?}"));
                }
            }
            if let Some(problem) = problem {
                wrong.push(format!(
                    "{} case {case} (KUI_FUZZ_SEED={seed:#x}):{log}: {problem}",
                    png.name
                ));
            }
        }
    }
    wrong
}

// ---- The runs ----

/// The seed and cases a seed: `KUI_FUZZ_SEED` (hex or decimal) and
/// `KUI_FUZZ_CASES` when set, else `SEED` and `cases`.
fn knobs(cases: usize) -> (u64, usize) {
    let seed = std::env::var("KUI_FUZZ_SEED").ok().and_then(|seed| {
        seed.strip_prefix("0x").map_or_else(
            || seed.parse().ok(),
            |hex| u64::from_str_radix(hex, 16).ok(),
        )
    });
    let asked = std::env::var("KUI_FUZZ_CASES")
        .ok()
        .and_then(|asked| asked.parse().ok());
    (seed.unwrap_or(SEED), asked.unwrap_or(cases))
}

/// Report what went wrong, at most 20 lines of it.
fn report(what: &str, wrong: &[String]) {
    let shown: Vec<&str> = wrong.iter().take(20).map(String::as_str).collect();
    assert!(
        wrong.is_empty(),
        "{what}: {} cases went wrong:\n{}",
        wrong.len(),
        shown.join("\n")
    );
}

#[test]
fn colour_readers_survive_mutated_faces() {
    let (seed, cases) = knobs(CASES);
    report("faces", &fuzz_faces(seed, cases));
}

#[test]
fn png_decode_survives_mutated_pngs() {
    let (seed, cases) = knobs(CASES * 4);
    report("pngs", &fuzz_pngs(seed, cases));
}

/// The long run: [`LONG_CASES`] cases a seed of each.
#[test]
#[ignore = "long: run by hand, --ignored"]
fn colour_readers_and_png_decode_survive_a_long_run() {
    let (seed, cases) = knobs(LONG_CASES);
    let mut wrong = fuzz_faces(seed, cases);
    wrong.extend(fuzz_pngs(seed, cases));
    report("long run", &wrong);
}
