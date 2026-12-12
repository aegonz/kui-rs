//! F-772's malformed-font corpus for colour bitmap glyphs: its harness,
//! the PNG cases and the sbix cases (the CBDT cases are
//! [`super::cbdt_corpus`]'s). Each case is Tuffy with a colour bitmap
//! table whose 20 ppem strike holds the case's records, run on its own
//! thread: the face is built and the glyph shaped first, then the glyph
//! goes through the two KUI entry points that read its record, the
//! worker's [`GlyphRasterizer::rasterize_key`] and the shaping thread's
//! [`GlyphRasterizer::ink_box`]. Those two calls are bounded in wall time
//! (a hang), in the thread's CPU time (work) and in the bytes it holds at
//! its peak (memory), and held to an outcome written down in F-772's
//! design before KUI decoded an image of its own; where png does
//! otherwise, the case says so. A panic is reported by the case's name,
//! as a panic. Every PNG case runs twice, as an sbix `png ` record and as
//! a CBDT format 17 record ([`check_pngs`]).
//!
//! Its broken copies, each failing the tests named: no IHDR pre-read
//! (`a_header_kui_refuses_is_never_decoded`, `malformed_sbix_records`); no
//! upper size bound (`a_header_kui_refuses_is_never_decoded`); no ppem 0
//! refusal (`an_sbix_strike_of_ppem_0_holds_nothing`); KUI picking its own
//! table (`kui_and_swash_read_the_same_colour_table`); sbix by its entry
//! alone (`the_colour_table_is_picked_by_swash_s_rule`); no `PLTE` length
//! check (`a_palette_of_part_entries_fails_at_its_decode`, a panic, and
//! `color_png`'s unit test); a 48 MiB drawing bound
//! (`a_largest_image_resampled_near_1_to_1_draws_within_the_bound`); png
//! with no memory limit (`png_error_paths_fail_at_the_decode`) or keeping
//! ICC profiles (`png_streams_that_draw`, past the small bound); no length
//! cap (`a_png_past_its_longest_is_refused`, `an_idat_bomb_is_bounded`)
//! or none at 1 MiB (`a_png_past_its_longest_is_refused`), each failing
//! `color_png`'s unit test too; an unreadable sbix failing every glyph of
//! its face (`kui_and_swash_read_the_same_colour_table`). The frame
//! check's copy fails `color_png`'s unit test, one texel off fails the
//! Apple hash, and png off kui-core's dependency gate fails it.

use std::sync::mpsc;
use std::time::Duration;

use swash::scale::StrikeWith;
use swash::scale::image::Content;

use super::cbdt_corpus::cbdt_png_face;
use super::color_tests::{
    cbdt_tables, font_file, small_image, tables_of, texels, thread_cpu, tuffy_glyph, tuffy_sbix,
};
use super::*;
use crate::color_glyph::MAX_SIDE;
use crate::color_glyph::tests::record;
use crate::library::tests::{TUFFY, bundled};
use crate::{TextEngine, TextStyle};

// ---- PNG builders: every chunk's CRC right unless a case says not. ----

/// CRC-32 as PNG chunks carry it (ISO 3309, reflected, 0xEDB88320).
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xEDB8_8320
            };
        }
    }
    !crc
}

/// A PNG chunk: length, tag, data and its CRC.
pub(crate) fn chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut bytes = (data.len() as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(tag);
    bytes.extend_from_slice(data);
    let mut summed = tag.to_vec();
    summed.extend_from_slice(data);
    bytes.extend_from_slice(&crc32(&summed).to_be_bytes());
    bytes
}

pub(super) fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// `raw` as a zlib stream of stored (uncompressed) deflate blocks.
pub(crate) fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = if raw.is_empty() {
        vec![&[]]
    } else {
        raw.chunks(65_535).collect()
    };
    for (n, block) in blocks.iter().enumerate() {
        zlib.push(u8::from(n + 1 == blocks.len()));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32(raw).to_be_bytes());
    zlib
}

/// Bits of a deflate stream, least significant first (RFC 1951 §3.1.1).
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, value: u64, count: u32) {
        self.acc |= value << self.n;
        self.n += count;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// A Huffman code, most significant bit first.
    fn code(&mut self, code: u32, len: u32) {
        self.put(u64::from(code.reverse_bits() >> (32 - len)), len);
    }

    /// An empty block of dynamic Huffman codes, 96 bits: literal 0 and end
    /// of block of 1 bit each, two distance codes of 1 bit, all sent with
    /// a code-length code of 18 (a run of zeros), 0 and 1. An inflater
    /// builds its tables for each one and gets no byte from it.
    fn empty_dynamic_block(&mut self) {
        self.put(0, 1); // not the last block
        self.put(2, 2); // dynamic Huffman codes
        self.put(0, 5); // 257 literal and length codes
        self.put(1, 5); // 2 distance codes
        self.put(14, 4); // 18 code-length code lengths
        // In their order (16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3,
        // 13, 2, 14, 1): 18 of 1 bit, 0 and 1 of 2 bits.
        for length in [0, 0, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2] {
            self.put(length, 3);
        }
        // The canonical code: 18 is 0, 0 is 10, 1 is 11.
        let one = |bits: &mut Self| bits.code(0b11, 2);
        one(self); // literal 0
        for zeros in [138, 117] {
            self.code(0, 1); // 18: a run of zeros
            self.put(zeros - 11, 7);
        }
        one(self); // end of block
        one(self); // distance 1
        one(self); // distance 2
        self.code(1, 1); // end of block (literal 0 is 0)
    }
}

/// A zlib stream of `blocks` empty blocks ([`Bits::empty_dynamic_block`]),
/// then a last block of fixed Huffman codes (RFC 1951 §3.2.6) that
/// inflates to `zeros` zero bytes (at least 1) from about `zeros / 160`
/// of input: one literal 0, copies of 258 bytes at distance 1, then
/// literal 0s.
pub(super) fn zlib_zeros(blocks: usize, zeros: usize) -> Vec<u8> {
    let (copies, rest) = (zeros.saturating_sub(1) / 258, zeros.saturating_sub(1) % 258);
    let mut bits = Bits {
        out: vec![0x78, 0x01],
        acc: 0,
        n: 0,
    };
    for _ in 0..blocks {
        bits.empty_dynamic_block();
    }
    bits.put(1, 1); // the last block
    bits.put(1, 2); // fixed Huffman codes
    bits.code(0x30, 8); // literal 0
    for _ in 0..copies {
        bits.code(0xC5, 8); // length 258 (symbol 285)
        bits.code(0, 5); // distance 1
    }
    for _ in 0..rest {
        bits.code(0x30, 8); // literal 0
    }
    bits.code(0, 7); // end of block
    if bits.n > 0 {
        bits.put(0, 8 - bits.n);
    }
    let b = (zeros.max(1) % 65_521) as u32;
    let mut out = bits.out;
    out.extend_from_slice(&((b << 16) | 1).to_be_bytes());
    out
}

/// A fixed Huffman code of the literal or length symbol `symbol`
/// (RFC 1951 §3.2.6).
fn fixed(bits: &mut Bits, symbol: u32) {
    match symbol {
        0..=143 => bits.code(0x30 + symbol, 8),
        144..=255 => bits.code(0x190 + symbol - 144, 9),
        256..=279 => bits.code(symbol - 256, 7),
        _ => bits.code(0xC0 + symbol - 280, 8),
    }
}

/// A zlib stream of `raw` in one block of fixed Huffman codes, each run
/// that repeats the bytes 1 to 4 before it copied (258 bytes at most a
/// copy), every other byte a literal: an image whose filtered rows are a
/// few runs each ([`rgba8_runs`]) in a few bytes a row.
pub(super) fn zlib_runs(raw: &[u8]) -> Vec<u8> {
    // The lengths each length symbol from 257 starts at, and its extra
    // bits.
    const BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    let mut bits = Bits {
        out: vec![0x78, 0x01],
        acc: 0,
        n: 0,
    };
    bits.put(1, 1); // the last block
    bits.put(1, 2); // fixed Huffman codes
    let mut at = 0;
    while at < raw.len() {
        let run = |back: usize| {
            if back > at {
                return 0;
            }
            (0..258.min(raw.len() - at))
                .take_while(|&i| raw[at + i] == raw[at + i - back])
                .count()
        };
        let (length, back) = (1..=4).map(|back| (run(back), back)).max().unwrap();
        if length >= 3 {
            let code = BASE.iter().rposition(|&base| base <= length).unwrap();
            fixed(&mut bits, 257 + code as u32);
            bits.put((length - BASE[code]) as u64, EXTRA[code]);
            bits.code(back as u32 - 1, 5); // distances 1 to 4: codes 0 to 3
            at += length;
        } else {
            fixed(&mut bits, u32::from(raw[at]));
            at += 1;
        }
    }
    fixed(&mut bits, 256); // end of block
    if bits.n > 0 {
        bits.put(0, 8 - bits.n);
    }
    let mut out = bits.out;
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

/// An 8-bit RGBA PNG of `w` × `h` texels, `texel(x, y)` each, its rows
/// filtered by Sub (each byte less the one a texel before) and compressed
/// by runs ([`zlib_runs`]): a large image whose texels step evenly along
/// a row in a few KB, within `color_png`'s cap where its rows stored are
/// not.
pub(crate) fn rgba8_runs(w: u32, h: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..h {
        let row: Vec<u8> = (0..w).flat_map(|x| texel(x, y)).collect();
        raw.push(1);
        raw.extend(
            (0..row.len()).map(|at| row[at].wrapping_sub(at.checked_sub(4).map_or(0, |a| row[a]))),
        );
    }
    file(ihdr([w, h], 8, 6, 0), &[chunk(b"IDAT", &zlib_runs(&raw))])
}

/// A zlib stream that inflates to about `bytes` zero bytes from about
/// `bytes / 160` of input ([`zlib_zeros`]).
pub(super) fn zlib_bomb(bytes: usize) -> Vec<u8> {
    zlib_zeros(0, 1 + bytes.saturating_sub(1) / 258 * 258)
}

/// An `IHDR` chunk.
pub(super) fn ihdr(size: [u32; 2], depth: u8, colour: u8, interlace: u8) -> Vec<u8> {
    let mut data = size[0].to_be_bytes().to_vec();
    data.extend_from_slice(&size[1].to_be_bytes());
    data.extend_from_slice(&[depth, colour, 0, 0, interlace]);
    chunk(b"IHDR", &data)
}

/// A PNG file: its signature, `IHDR`, the `chunks` given, then `IEND`.
pub(super) fn file(header: Vec<u8>, chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&header);
    for piece in chunks {
        bytes.extend_from_slice(piece);
    }
    bytes.extend_from_slice(&chunk(b"IEND", &[]));
    bytes
}

/// Rows of packed samples as unfiltered scanlines (filter byte 0 each).
pub(super) fn scanlines(rows: &[Vec<u8>]) -> Vec<u8> {
    rows.iter()
        .flat_map(|row| std::iter::once(0).chain(row.iter().copied()))
        .collect()
}

/// A non-interlaced PNG of `rows` (packed samples), stored.
pub(super) fn png_of(
    size: [u32; 2],
    depth: u8,
    colour: u8,
    before: &[Vec<u8>],
    rows: &[Vec<u8>],
) -> Vec<u8> {
    let mut chunks = before.to_vec();
    chunks.push(chunk(b"IDAT", &zlib_stored(&scanlines(rows))));
    file(ihdr(size, depth, colour, 0), &chunks)
}

/// An 8-bit RGBA PNG of `w` × `h` texels, `texel(x, y)` each, stored.
pub(crate) fn rgba8(w: u32, h: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = (0..h)
        .map(|y| (0..w).flat_map(|x| texel(x, y)).collect())
        .collect();
    png_of([w, h], 8, 6, &[], &rows)
}

/// The same image interlaced (Adam7): each pass's sub-image, in order.
fn rgba8_interlaced(w: u32, h: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    const PASSES: [(u32, u32, u32, u32); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let mut raw = Vec::new();
    for (x0, y0, dx, dy) in PASSES {
        let xs: Vec<u32> = (x0..w).step_by(dx as usize).collect();
        if xs.is_empty() {
            continue;
        }
        for y in (y0..h).step_by(dy as usize) {
            raw.push(0);
            for &x in &xs {
                raw.extend_from_slice(&texel(x, y));
            }
        }
    }
    file(ihdr([w, h], 8, 6, 1), &[chunk(b"IDAT", &zlib_stored(&raw))])
}

/// A distinct opaque texel for each pixel of a small image.
pub(super) fn tile(x: u32, y: u32) -> [u8; 4] {
    [(x * 40) as u8, (y * 40) as u8, 200, 255]
}

// ---- The bounded run ----

/// The wall time a case may take after its face is built: a hang is
/// infinite, so this only keeps load from failing a case.
pub(super) const WALL: Duration = Duration::from_secs(10);

/// The CPU time a case's thread may spend after its face is built.
pub(super) const CPU: Duration = Duration::from_secs(1);

/// The bytes a case may hold at its peak: one refused before its decode,
/// and any other. A refusal holds 256 bytes; one that reached png's header
/// read would hold about 20 KB, so 4 KiB (F-772's design had 64 KiB) tells the
/// two apart. A drawing's worst is a 1024 px image ([`MAX_SIDE`]) drawn
/// near 1:1, at 1023 px: its decode (4 MiB), the resampler's linear-light
/// copy (16 MiB), its pass across (16 MiB) and down (16 MiB), and the
/// image drawn into (4 MiB), about 56 MiB, which the near-1:1 control
/// measures; 64 MiB holds it (F-772's design had 48 MiB, from a 512 px
/// draw's 33 MiB).
pub(super) const REFUSING: u64 = 4 << 10;
pub(super) const DRAWING: u64 = 64 << 20;

/// The bytes a case that fails at its decode may hold: what png takes for
/// itself (about 1.2 MiB at most, `color_png`'s limit and what it leaves
/// uncharged), with room.
pub(super) const FAILING: u64 = 3 << 19;

/// The bytes a case whose image is at most [`SMALL_TEXELS`] (or that draws
/// no image) may hold: its decode, png's working buffers and the image
/// drawn, 39 KB at most in the corpus. An ICC profile or text png kept
/// rather than skipped (a bomb's 52 KB compressed, up to 1 MiB inflated)
/// passes it.
pub(super) const SMALL: u64 = 64 << 10;

/// The texels of an image [`SMALL`] bounds: 64 × 64.
const SMALL_TEXELS: usize = 64 * 64;

/// The bytes a 1024 px image drawn at its own size may hold: its decode
/// and the image drawn into (8 MiB), with room. No resample runs, so a
/// decoder or resampler that kept another copy passes it.
const DRAWN_AT_ITS_SIZE: u64 = 12 << 20;

/// `expect`, for a 1024 px image drawn at its own size
/// ([`DRAWN_AT_ITS_SIZE`]).
fn at_its_size(expect: Expect) -> Expect {
    Expect::Within(DRAWN_AT_ITS_SIZE, Box::new(expect))
}

impl Expect {
    /// The bytes a case held to this outcome may hold at its peak.
    pub(super) fn bound(&self) -> u64 {
        let small = |texels: usize| {
            if texels <= SMALL_TEXELS {
                SMALL
            } else {
                DRAWING
            }
        };
        match self {
            Self::Refused => REFUSING,
            Self::FailsDecoding => FAILING,
            Self::Draws(w, h, _) | Self::Resampled(w, h, _) => small(*w as usize * *h as usize),
            Self::Paints(_, texels) => small(texels.len()),
            Self::Covers(_, coverage) => small(coverage.len()),
            Self::Mask([left, top, right, bottom]) => {
                small(((right - left) * (bottom - top)).unsigned_abs() as usize)
            }
            Self::Outline | Self::Nothing | Self::Colr => SMALL,
            Self::Within(bound, _) => *bound,
        }
    }
}

/// What a case's thread measures, from [`Meter::arm`] to [`Meter::stop`].
pub(super) struct Meter {
    armed: Option<mpsc::Sender<()>>,
    base: i64,
    cpu: Option<Duration>,
    read: Option<(u64, Option<Duration>)>,
}

impl Meter {
    /// Start measuring, and the wall clock: the bytes held now are the
    /// base.
    pub(super) fn arm(&mut self) {
        self.base = crate::glyph_bounds::tests::arm_peak();
        self.cpu = thread_cpu();
        if let Some(armed) = self.armed.take() {
            let _ = armed.send(());
        }
    }

    /// Stop measuring: the peak above the base, and the CPU time spent.
    pub(super) fn stop(&mut self) {
        let peak = crate::glyph_bounds::tests::peak_since(self.base);
        let cpu = thread_cpu()
            .zip(self.cpu)
            .map(|(now, then)| now.saturating_sub(then));
        self.read = Some((peak, cpu));
    }
}

/// How a bounded run ended.
#[derive(Debug)]
pub(super) enum Ended<T> {
    Done {
        value: T,
        /// Peak bytes held above the base.
        peak: u64,
        cpu: Option<Duration>,
    },
    Panicked,
    TimedOut,
}

/// Run `work` on its own thread. The wall clock starts once it arms its
/// [`Meter`] (after its setup). A hung thread is left spinning; the test
/// process ends it.
pub(super) fn bounded<T: Send + 'static>(
    work: impl FnOnce(&mut Meter) -> T + Send + 'static,
) -> Ended<T> {
    let (armed, on_armed) = mpsc::channel();
    let (done, on_done) = mpsc::channel();
    std::thread::spawn(move || {
        let mut meter = Meter {
            armed: Some(armed),
            base: 0,
            cpu: None,
            read: None,
        };
        let value = work(&mut meter);
        let (peak, cpu) = meter.read.expect("a case arms and stops its meter");
        let _ = done.send((value, peak, cpu));
    });
    // Setup (building the face and engine) is not timed, but not endless.
    match on_armed.recv_timeout(Duration::from_mins(2)) {
        Ok(()) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => return Ended::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => return Ended::Panicked,
    }
    match on_done.recv_timeout(WALL) {
        Ok((value, peak, cpu)) => Ended::Done { value, peak, cpu },
        Err(mpsc::RecvTimeoutError::Timeout) => Ended::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => Ended::Panicked,
    }
}

// ---- Cases ----

/// Tuffy with the sbix table `sbix`.
fn face_of(sbix: Vec<u8>) -> Vec<u8> {
    let mut tables = tables_of(TUFFY);
    tables.push((*b"sbix", sbix));
    font_file(&tables)
}

/// Tuffy with one 20 ppem sbix strike of `records`, by character.
fn face(records: &[(char, Vec<u8>)]) -> Vec<u8> {
    face_of(tuffy_sbix(records))
}

/// The glyph a case asks for.
#[derive(Clone, Copy, Debug)]
pub(super) enum Ask {
    /// The glyph shaping gives for the character.
    Char(char),
    /// The same, shaped and drawn at this size, px.
    CharAt(char, f32),
    /// The first glyph id past the face's `maxp` count.
    PastMaxp,
}

/// What one glyph gives through both entry points.
#[derive(Debug, PartialEq)]
pub(super) struct Glyph {
    pub(super) answer: Result<bool, ColorFailed>,
    pub(super) colour: bool,
    /// Its image's box, as [`box_of`] gives it.
    pub(super) placed: Option<[i32; 4]>,
    pub(super) texels: Vec<[u8; 4]>,
    /// A coverage image's bytes (drawn, not colour).
    pub(super) coverage: Vec<u8>,
    pub(super) ink: Option<[i32; 4]>,
    /// The bitmap strike it was drawn from, `None` for an outline: what
    /// tells an outline from a CBDT coverage bitmap, which is also drawn,
    /// not colour, and boxed by its ink.
    pub(super) strike: Option<u32>,
}

/// Draw `ask` from `file` at 20 px (or its own size) through
/// [`GlyphRasterizer::rasterize_key`] and [`GlyphRasterizer::ink_box`], on
/// its own thread, bounded. Setup shapes the glyph and warms the
/// rasterizer on a glyph with no record (`z`), so the measure is the
/// glyph's alone.
pub(super) fn run(file: Vec<u8>, ask: Ask) -> Ended<Glyph> {
    let size = match ask {
        Ask::CharAt(_, size) => size,
        Ask::Char(_) | Ask::PastMaxp => 20.0,
    };
    bounded(move |meter| {
        let library = bundled().font_data(file).default_family("Tuffy").build();
        let mut engine = TextEngine::new(&library);
        let mut key_of = |ch: char| {
            let shaped = engine
                .shape_style(
                    &ch.to_string(),
                    &TextStyle::default().font_size(size),
                    None,
                    1.0,
                )
                .clone();
            let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
            (key, engine.font_of(key).expect("the face").clone())
        };
        let (warm, font) = key_of('z');
        let key = match ask {
            Ask::Char(ch) | Ask::CharAt(ch, _) => key_of(ch).0,
            Ask::PastMaxp => {
                let count = font.as_swash().metrics(&[]).glyph_count;
                let mut cache = warm.cache_key(font.0.id());
                cache.glyph_id = count;
                GlyphKey::of(warm.library_tag(), warm.face_index(), &cache)
            }
        };
        // Timed as the raster worker's is (F-783).
        let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
        let mut out = RasterImage::new();
        let _ = rasterizer.rasterize_key(&font, warm, &mut out);
        let _ = rasterizer.ink_box(&font, warm);
        meter.arm();
        let answer = rasterizer.rasterize_key(&font, key, &mut out);
        let ink = rasterizer.ink_box(&font, key);
        meter.stop();
        let colour = out.0.content == Content::Color;
        Glyph {
            answer,
            colour,
            placed: (answer == Ok(true))
                .then(|| box_of(out.0.placement))
                .flatten(),
            texels: if colour { texels(&out) } else { Vec::new() },
            coverage: if colour || answer != Ok(true) {
                Vec::new()
            } else {
                out.0.data.clone()
            },
            ink,
            strike: out.1,
        }
    })
}

/// What a case is held to, written before KUI decoded an image.
#[derive(Clone, Debug)]
pub(super) enum Expect {
    /// Drawn from its PNG at the strike's size: these texels, its box
    /// placed by the origin `(0, 0)`, its ink box the same.
    Draws(u32, u32, Vec<[u8; 4]>),
    /// Fails, counted, at its decode: its box comes from its record, so it
    /// has one.
    FailsDecoding,
    /// Refused before anything is decoded: failed, counted, no box, at a
    /// refusal's peak.
    Refused,
    /// No bitmap: its outline draws (coverage, with a box, from no
    /// strike).
    Outline,
    /// No bitmap and no outline: nothing draws, and it has no box.
    Nothing,
    /// A CBDT coverage bitmap draws in this box.
    Mask([i32; 4]),
    /// Drawn resampled to `w` × `h`, placed by the origin `(0, 0)`, every
    /// texel within 1 of this one (the image is all of it).
    Resampled(u32, u32, [u8; 4]),
    /// A colour image draws in this box, these texels.
    Paints([i32; 4], Vec<[u8; 4]>),
    /// A coverage image draws in this box, these bytes.
    Covers([i32; 4], Vec<u8>),
    /// No bitmap: its COLR layer draws (Tuffy's `A` in R 200 G 100 B 50
    /// at alpha 128).
    Colr,
    /// This outcome, its peak held to these bytes rather than to its own
    /// bound ([`Expect::bound`]).
    Within(u64, Box<Expect>),
}

/// Check one case, adding what is wrong to `wrong` by `name`.
pub(super) fn check(wrong: &mut Vec<String>, name: &str, file: Vec<u8>, ask: Ask, expect: Expect) {
    let ended = run(file, ask);
    let Ended::Done { value, peak, cpu } = ended else {
        wrong.push(format!("{name}: {ended:?}"));
        return;
    };
    let bound = expect.bound();
    let expect = match expect {
        Expect::Within(_, expect) => *expect,
        expect => expect,
    };
    if peak > bound {
        wrong.push(format!("{name}: peak {peak} B over {bound}"));
    }
    if let Some(cpu) = cpu.filter(|&cpu| cpu > CPU) {
        wrong.push(format!("{name}: {cpu:?} of CPU"));
    }
    let held = match &expect {
        Expect::Draws(w, h, texels) => {
            let placed = Some([0, -(*h as i32), *w as i32, 0]);
            value.answer == Ok(true)
                && value.colour
                && value.placed == placed
                && value.ink == placed
                && value.texels == *texels
        }
        Expect::FailsDecoding => value.answer == Err(ColorFailed) && value.ink.is_some(),
        Expect::Refused => value.answer == Err(ColorFailed) && value.ink.is_none(),
        Expect::Outline => {
            value.answer == Ok(true)
                && !value.colour
                && value.strike.is_none()
                && value.placed.is_some()
                && value.ink == value.placed
        }
        Expect::Nothing => {
            value.answer == Ok(false) && value.placed.is_none() && value.ink.is_none()
        }
        Expect::Mask(placed) => {
            value.answer == Ok(true)
                && !value.colour
                && value.placed == Some(*placed)
                && value.ink == value.placed
        }
        Expect::Resampled(w, h, texel) => {
            let placed = Some([0, -(*h as i32), *w as i32, 0]);
            value.answer == Ok(true)
                && value.colour
                && value.placed == placed
                && value.ink == placed
                && value.texels.len() == *w as usize * *h as usize
                && value
                    .texels
                    .iter()
                    .all(|t| t.iter().zip(texel).all(|(a, b)| a.abs_diff(*b) <= 1))
        }
        Expect::Paints(placed, texels) => {
            value.answer == Ok(true)
                && value.colour
                && value.placed == Some(*placed)
                && value.ink == value.placed
                && value.texels == *texels
        }
        Expect::Covers(placed, coverage) => {
            value.answer == Ok(true)
                && !value.colour
                && value.placed == Some(*placed)
                && value.ink == value.placed
                && value.coverage == *coverage
        }
        Expect::Colr => {
            let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
            value.answer == Ok(true)
                && value.colour
                && value.texels.iter().any(|t| {
                    near(t[0], 200) && near(t[1], 100) && near(t[2], 50) && near(t[3], 128)
                })
        }
        // Unwrapped above: one inside another holds nothing.
        Expect::Within(..) => false,
    };
    if !held {
        wrong.push(format!("{name}: {value:?}, not {expect:?}"));
    }
    eprintln!("{name}: peak {peak} B, {cpu:?}");
}

/// Check every case of `cases`: they all run before any is reported.
pub(super) fn check_all(cases: Vec<(&str, Vec<u8>, Ask, Expect)>) {
    let mut wrong = Vec::new();
    for (name, file, ask, expect) in cases {
        check(&mut wrong, name, file, ask, expect);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

impl Expect {
    /// The same outcome for the PNG as a CBDT record placed by bearings 0
    /// ([`cbdt_png_face`]): its box `(0, 0)` to `(w, h)`, y down, where an
    /// sbix record of origin offsets 0 has `(0, -h)` to `(w, 0)`.
    fn in_cbdt(self) -> Self {
        match self {
            Self::Draws(w, h, texels) => Self::Paints([0, 0, w as i32, h as i32], texels),
            Self::Within(bound, expect) => Self::Within(bound, Box::new(expect.in_cbdt())),
            other => other,
        }
    }
}

/// A PNG case: one glyph `A` whose image is the PNG `png`.
pub(super) struct PngCase {
    name: &'static str,
    png: Vec<u8>,
    expect: Expect,
}

/// One glyph `A` whose image is a PNG of `png`.
fn png_case(name: &'static str, png: Vec<u8>, expect: Expect) -> PngCase {
    PngCase { name, png, expect }
}

/// Check every case of `cases` twice: as an sbix `png ` record (origin
/// offsets 0) and as a CBDT format 17 record ([`cbdt_png_face`], its
/// metrics 1 × 1, which the PNG's header overrides). They all run before
/// any is reported.
fn check_pngs(cases: Vec<PngCase>) {
    let mut wrong = Vec::new();
    for PngCase { name, png, expect } in cases {
        let sbix = face(&[('A', record([0, 0], b"png ", &png))]);
        let cbdt = cbdt_png_face('A', &png);
        check(
            &mut wrong,
            &format!("{name} in sbix"),
            sbix,
            Ask::Char('A'),
            expect.clone(),
        );
        check(
            &mut wrong,
            &format!("{name} in CBDT"),
            cbdt,
            Ask::Char('A'),
            expect.in_cbdt(),
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 16-bit samples, big-endian, as a row's bytes.
pub(super) fn wide(samples: impl IntoIterator<Item = u16>) -> Vec<u8> {
    samples.into_iter().flat_map(u16::to_be_bytes).collect()
}

/// A 16-bit RGBA PNG of `w` × `h` texels, `texel(x, y)` each, stored.
pub(crate) fn rgba16(w: u32, h: u32, texel: impl Fn(u32, u32) -> [u16; 4]) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = (0..h)
        .map(|y| wide((0..w).flat_map(|x| texel(x, y))))
        .collect();
    png_of([w, h], 16, 6, &[], &rows)
}

/// The near-1:1 resample control: a 1024 px image ([`MAX_SIDE`]) in a
/// 1024 ppem strike, drawn at 1023 px, holds the resampler's whole working
/// set (the drawing bound's derivation) and draws within it.
#[test]
fn a_largest_image_resampled_near_1_to_1_draws_within_the_bound() {
    let colour = [10, 200, 30, 255];
    let png = rgba8_runs(MAX_SIDE, MAX_SIDE, |_, _| colour);
    let mut sbix = tuffy_sbix(&[('A', record([0, 0], b"png ", &png))]);
    // The one strike's ppem, after the 12-byte header and its offset.
    sbix[12..14].copy_from_slice(&1024_u16.to_be_bytes());
    check_all(vec![(
        "1024 px at 1023",
        face_of(sbix),
        Ask::CharAt('A', 1023.0),
        Expect::Resampled(1023, 1023, colour),
    )]);
}

/// Positive controls: an 8-bit RGBA PNG and its interlaced copy draw the
/// same exact texels, and a 1024 px one (at [`MAX_SIDE`], compressed: its
/// rows stored pass the 1 MiB cap) draws within the bound of an image
/// drawn at its own size.
#[test]
fn an_8_bit_png_draws_exactly() {
    let side = MAX_SIDE;
    let big = |x: u32, y: u32| [x as u8, y as u8, (x >> 8) as u8 ^ (y >> 8) as u8, 255];
    check_pngs(vec![
        png_case("rgba8", rgba8(4, 3, tile), Expect::Draws(4, 3, tiles(4, 3))),
        png_case(
            "rgba8 interlaced",
            rgba8_interlaced(4, 3, tile),
            Expect::Draws(4, 3, tiles(4, 3)),
        ),
        png_case(
            "rgba8 at MAX_SIDE",
            rgba8_runs(side, side, big),
            at_its_size(Expect::Draws(
                side,
                side,
                (0..side)
                    .flat_map(|y| (0..side).map(move |x| big(x, y)))
                    .collect(),
            )),
        ),
    ]);
}

/// Rows of one 8-bit sample a texel, as a grey PNG's rows.
pub(super) fn narrow(rows: &[&[u8]]) -> Vec<Vec<u8>> {
    rows.iter().map(|row| row.to_vec()).collect()
}

/// Every colour type at 8 and 16 bits (and grey under 8) draws,
/// to exact texels: 16 bits keep their high byte, grey is copied to each
/// colour channel, a tRNS colour is clear, and no alpha is opaque.
#[test]
fn every_depth_and_colour_type_draws() {
    let trns = |key: u16| vec![chunk(b"tRNS", &key.to_be_bytes())];
    let rgb_trns = vec![chunk(b"tRNS", &wide([10, 20, 30]))];
    let grey = |v: u8, a: u8| [v, v, v, a];
    check_pngs(vec![
        png_case(
            "rgba16",
            rgba16(2, 2, |x, y| {
                [0x1234 + x as u16, 0xab00 | y as u16, 0xff01, 0x80ff]
            }),
            Expect::Draws(2, 2, vec![[0x12, 0xab, 0xff, 0x80]; 4]),
        ),
        png_case(
            "rgb8",
            png_of([2, 1], 8, 2, &[], &narrow(&[&[1, 2, 3, 4, 5, 6]])),
            Expect::Draws(2, 1, vec![[1, 2, 3, 255], [4, 5, 6, 255]]),
        ),
        png_case(
            "rgb16",
            png_of([1, 1], 16, 2, &[], &[wide([0x0102, 0x0304, 0x0506])]),
            Expect::Draws(1, 1, vec![[1, 3, 5, 255]]),
        ),
        png_case(
            "grey8",
            png_of([3, 1], 8, 0, &[], &narrow(&[&[0, 128, 255]])),
            Expect::Draws(3, 1, vec![grey(0, 255), grey(128, 255), grey(255, 255)]),
        ),
        png_case(
            "grey16",
            png_of([2, 1], 16, 0, &[], &[wide([0x7f01, 0xfffe])]),
            Expect::Draws(2, 1, vec![grey(0x7f, 255), grey(0xff, 255)]),
        ),
        png_case(
            "grey2",
            png_of([4, 1], 2, 0, &[], &narrow(&[&[0b00_01_10_11]])),
            Expect::Draws(
                4,
                1,
                vec![grey(0, 255), grey(85, 255), grey(170, 255), grey(255, 255)],
            ),
        ),
        png_case(
            "grey8 tRNS",
            png_of([2, 1], 8, 0, &trns(7), &narrow(&[&[7, 8]])),
            Expect::Draws(2, 1, vec![grey(7, 0), grey(8, 255)]),
        ),
        png_case(
            "grey16 tRNS",
            png_of([2, 1], 16, 0, &trns(0x0102), &[wide([0x0102, 0x0103])]),
            Expect::Draws(2, 1, vec![grey(1, 0), grey(1, 255)]),
        ),
        png_case(
            "grey-alpha8",
            png_of([2, 1], 8, 4, &[], &narrow(&[&[9, 10, 200, 0]])),
            Expect::Draws(2, 1, vec![grey(9, 10), grey(200, 0)]),
        ),
        png_case(
            "grey-alpha16",
            png_of([1, 1], 16, 4, &[], &[wide([0x4321, 0x8765])]),
            Expect::Draws(1, 1, vec![grey(0x43, 0x87)]),
        ),
        png_case(
            "rgb8 tRNS",
            png_of(
                [2, 1],
                8,
                2,
                &rgb_trns,
                &narrow(&[&[10, 20, 30, 10, 20, 31]]),
            ),
            Expect::Draws(2, 1, vec![[10, 20, 30, 0], [10, 20, 31, 255]]),
        ),
    ]);
}

/// An `IHDR` chunk's 13 bytes: `size`, then depth, colour type,
/// compression, filter and interlace.
fn ihdr_raw(size: [u32; 2], rest: [u8; 5]) -> Vec<u8> {
    let mut data = size[0].to_be_bytes().to_vec();
    data.extend_from_slice(&size[1].to_be_bytes());
    data.extend_from_slice(&rest);
    data
}

/// Every header KUI refuses: a size past [`MAX_SIDE`] (with a
/// row of data), none, and what the PNG spec does not define, refused
/// before anything is decoded, at a refusal's peak. A 1024 px header over
/// one row of data passes the header and fails its decode, bounded.
#[test]
fn a_header_kui_refuses_is_never_decoded() {
    let one_row = |w: u32| zlib_stored(&vec![0; 1 + 4 * w as usize]);
    let with_row = |size: [u32; 2]| file(ihdr(size, 8, 6, 0), &[chunk(b"IDAT", &one_row(size[0]))]);
    let header = |data: Vec<u8>| file(chunk(b"IHDR", &data), &[]);
    let mut cases = vec![
        png_case("32768 square", with_row([32768, 32768]), Expect::Refused),
        png_case("16384 square", with_row([16384, 16384]), Expect::Refused),
        png_case("1025 wide", with_row([MAX_SIDE + 1, 1]), Expect::Refused),
        png_case("0 high", with_row([4, 0]), Expect::Refused),
        // Its texels (4 MiB) are allocated before its decode fails.
        png_case(
            "1024 square over one row",
            with_row([MAX_SIDE, MAX_SIDE]),
            Expect::Within(FAILING + (4 << 20), Box::new(Expect::FailsDecoding)),
        ),
    ];
    for (name, rest) in [
        ("depth 3", [3, 6, 0, 0, 0]),
        ("colour type 5", [8, 5, 0, 0, 0]),
        ("16-bit palette", [16, 3, 0, 0, 0]),
        ("4-bit RGBA", [4, 6, 0, 0, 0]),
        ("compression 1", [8, 6, 1, 0, 0]),
        ("filter 1", [8, 6, 0, 1, 0]),
        ("interlace 2", [8, 6, 0, 0, 2]),
    ] {
        cases.push(png_case(
            name,
            header(ihdr_raw([4, 4], rest)),
            Expect::Refused,
        ));
    }
    // Past MAX_SIDE in a strike of 2000 ppem: drawn at 20 px its box is
    // 20 px, so only the header's own bound refuses it.
    let mut short = header(ihdr_raw([4, 4], [8, 6, 0, 0, 0]));
    short[11] = 12;
    cases.push(png_case("IHDR of 12 bytes", short, Expect::Refused));
    let mut tag = header(ihdr_raw([4, 4], [8, 6, 0, 0, 0]));
    tag[15] = b'X';
    cases.push(png_case("IHDX", tag, Expect::Refused));
    check_pngs(cases);
    let mut big_strike = tuffy_sbix(&[('A', record([0, 0], b"png ", &with_row([2000, 2000])))]);
    big_strike[12..14].copy_from_slice(&2000_u16.to_be_bytes());
    check_all(vec![(
        "2000 square in a 2000 ppem strike",
        face_of(big_strike),
        Ask::Char('A'),
        Expect::Refused,
    )]);
}

/// The inflated size of a bomb that fits a small image's longest PNG
/// ([`a_png_past_its_longest_is_refused`]): 8 MiB from about 52 KB.
const BOMB: usize = 8 << 20;

/// A characterization of png: a 1 × 1 RGBA PNG whose one IDAT inflates
/// to 8 MiB ([`BOMB`]). png inflates the rows it needs and stops, so it
/// draws its one clear texel within the small bound; no KUI line can be
/// broken to fail this, it pins what png does. One that inflates to 128
/// MiB is longer than its rows stored, and refused before its decode.
#[test]
fn an_idat_bomb_is_bounded() {
    let bomb = |bytes| file(ihdr([1, 1], 8, 6, 0), &[chunk(b"IDAT", &zlib_bomb(bytes))]);
    check_pngs(vec![
        png_case("IDAT bomb", bomb(BOMB), Expect::Draws(1, 1, vec![[0; 4]])),
        png_case("IDAT bomb of 128 MiB", bomb(128 << 20), Expect::Refused),
    ]);
}

/// A PNG is no longer than its rows stored, plus room, and never past 1
/// MiB (`color_png`'s cap), in both tables: a 2 × 1 RGBA one (one row of
/// 1 + 8 bytes) padded to 9 + 16 + 64 KiB bytes draws, and one byte more
/// is refused before its decode; a 1024 px RGBA one (4 MiB of rows) at 1
/// MiB draws, and one byte more is refused.
#[test]
fn a_png_past_its_longest_is_refused() {
    let small = rgba8(2, 1, tile);
    let large = clear_png([1024; 2], 8, 0);
    let small_longest = 9 + 16 + (64 << 10);
    check_pngs(vec![
        png_case(
            "a PNG at its longest",
            padded(&small, small_longest),
            Expect::Draws(2, 1, tiles(2, 1)),
        ),
        png_case(
            "a PNG a byte past",
            padded(&small, small_longest + 1),
            Expect::Refused,
        ),
        png_case(
            "a 1024 px PNG at 1 MiB",
            padded(&large, 1 << 20),
            at_its_size(clear(1024)),
        ),
        png_case(
            "a 1024 px PNG a byte past 1 MiB",
            padded(&large, (1 << 20) + 1),
            Expect::Refused,
        ),
    ]);
}

/// `png` with a private ancillary chunk png skips put after its `IHDR`,
/// to make it `length` bytes (at least 12 more than it was: the chunk's
/// length, tag and CRC).
fn padded(png: &[u8], length: usize) -> Vec<u8> {
    let pad = chunk(b"prVt", &vec![0; length - png.len() - 12]);
    [&png[..33], &pad, &png[33..]].concat()
}

/// A PNG of `size` clear RGBA texels at `depth` bits (8 or 16), its rows
/// in a few KB, after `blocks` empty blocks ([`Bits::empty_dynamic_block`],
/// 12 bytes each).
fn clear_png(size: [u32; 2], depth: u8, blocks: usize) -> Vec<u8> {
    let rows = size[1] as usize * (1 + size[0] as usize * 4 * usize::from(depth) / 8);
    file(
        ihdr(size, depth, 6, 0),
        &[chunk(b"IDAT", &zlib_zeros(blocks, rows))],
    )
}

/// [`clear_png`] with as many empty blocks as fit in `length` bytes.
pub(super) fn empty_blocks_png(size: [u32; 2], depth: u8, length: usize) -> Vec<u8> {
    clear_png(size, depth, (length - clear_png(size, depth, 0).len()) / 12)
}

/// [`empty_blocks_png`] whose header claims one row more than its data
/// holds: its decode fails only after it has inflated every block.
pub(super) fn short_empty_blocks_png(size: [u32; 2], depth: u8, length: usize) -> Vec<u8> {
    let blocks = (length - clear_png(size, depth, 0).len()) / 12;
    let rows = size[1] as usize * (1 + size[0] as usize * 4 * usize::from(depth) / 8);
    file(
        ihdr([size[0], size[1] + 1], depth, 6, 0),
        &[chunk(b"IDAT", &zlib_zeros(blocks, rows))],
    )
}

/// `side` × `side` clear texels, drawn.
fn clear(side: u32) -> Expect {
    Expect::Draws(side, side, vec![[0; 4]; (side * side) as usize])
}

/// The CPU a PNG of the most empty blocks its cap allows costs: each
/// block costs png's inflater its tables, and gives no byte. A 256 × 256
/// RGBA one (its cap 333,057 bytes) and a 1024 × 1024 one (1 MiB, the
/// most any PNG may take) draw within the CPU bound; `--nocapture` prints
/// the CPU each took, the cost per MiB `color_png`'s cap states.
#[test]
fn a_longest_png_of_empty_blocks_draws_within_the_cpu_bound() {
    check_pngs(vec![
        png_case(
            "256 px of empty blocks",
            empty_blocks_png([256; 2], 8, 333_057),
            clear(256),
        ),
        png_case(
            "1024 px at 16 bits of empty blocks",
            empty_blocks_png([1024; 2], 16, 1 << 20),
            at_its_size(clear(1024)),
        ),
    ]);
}

/// Malformed sbix records. A record past the table's end, one
/// under its 8-byte header and a glyph past `maxp` are no record (the
/// outline draws); a `dupe` of a `dupe`, a `flip` of a `flip`, a `jpg `
/// and a PNG whose signature is wrong are refused before any decode.
#[test]
fn malformed_sbix_records() {
    let png = rgba8(4, 3, tile);
    let glyph = |ch| tuffy_glyph(ch).to_be_bytes();
    let mut past_end = tuffy_sbix(&[('A', record([0, 0], b"png ", &png))]);
    past_end.pop();
    let mut signature = png.clone();
    signature[1] = b'Q';
    check_all(vec![
        (
            "record past the table",
            face_of(past_end),
            Ask::Char('A'),
            Expect::Outline,
        ),
        (
            "record under its header",
            face(&[('A', vec![0; 7])]),
            Ask::Char('A'),
            Expect::Outline,
        ),
        (
            "glyph past maxp",
            face(&[('A', record([0, 0], b"png ", &png))]),
            Ask::PastMaxp,
            Expect::Nothing,
        ),
        (
            "dupe of a dupe",
            face(&[
                ('A', record([0, 0], b"png ", &png)),
                ('B', record([0, 0], b"dupe", &glyph('A'))),
                ('C', record([0, 0], b"dupe", &glyph('B'))),
            ]),
            Ask::Char('C'),
            Expect::Refused,
        ),
        (
            "flip of a flip",
            face(&[
                ('A', record([0, 0], b"png ", &png)),
                ('B', record([0, 0], b"flip", &glyph('A'))),
                ('C', record([0, 0], b"flip", &glyph('B'))),
            ]),
            Ask::Char('C'),
            Expect::Refused,
        ),
        (
            "dupe of a glyph with none",
            face(&[('C', record([0, 0], b"dupe", &glyph('B')))]),
            Ask::Char('C'),
            Expect::Refused,
        ),
        (
            "jpg",
            face(&[('A', record([0, 0], b"jpg ", &[0xff, 0xd8, 0xff]))]),
            Ask::Char('A'),
            Expect::Refused,
        ),
    ]);
    check_pngs(vec![png_case(
        "wrong signature",
        signature,
        Expect::Refused,
    )]);
}

/// An `fcTL` chunk: frame `sequence`, `size`, at (0, 0).
fn fctl(sequence: u32, size: [u32; 2]) -> Vec<u8> {
    let mut data = sequence.to_be_bytes().to_vec();
    for word in [size[0], size[1], 0, 0] {
        data.extend_from_slice(&word.to_be_bytes());
    }
    data.extend_from_slice(&[0, 1, 0, 10, 0, 0]);
    chunk(b"fcTL", &data)
}

/// An `acTL` chunk: `frames` frames, looped forever.
fn actl(frames: u32) -> Vec<u8> {
    let mut data = frames.to_be_bytes().to_vec();
    data.extend_from_slice(&0_u32.to_be_bytes());
    chunk(b"acTL", &data)
}

/// The zlib stream of an RGBA8 image of `w` × `h` texels.
fn rgba8_zlib(w: u32, h: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = (0..h)
        .map(|y| (0..w).flat_map(|x| texel(x, y)).collect())
        .collect();
    zlib_stored(&scanlines(&rows))
}

/// An ancillary chunk of `keyword`, compression method 0, then a zlib
/// stream that inflates to 8 MiB ([`BOMB`]; an `iCCP` or `zTXt` bomb).
fn bomb_chunk(tag: &[u8; 4], keyword: &[u8]) -> Vec<u8> {
    let mut data = keyword.to_vec();
    data.extend_from_slice(&[0, 0]);
    data.extend_from_slice(&zlib_bomb(BOMB));
    chunk(tag, &data)
}

/// `tile`'s texels over `w` × `h`, rows top to bottom.
pub(super) fn tiles(w: u32, h: u32) -> Vec<[u8; 4]> {
    (0..h)
        .flat_map(|y| (0..w).map(move |x| tile(x, y)))
        .collect()
}

/// An APNG over `tile`'s 4 × 3 image: `acTL`, then `chunks`.
fn apng(frames: u32, chunks: Vec<Vec<u8>>) -> Vec<u8> {
    let mut all = vec![actl(frames)];
    all.extend(chunks);
    file(ihdr([4, 3], 8, 6, 0), &all)
}

/// Damaged PNG streams: cut in its IDAT, a header alone, no image
/// data, an empty IDAT and a bad CRC fail, counted, at their decode; so
/// does an APNG whose first frame is smaller than its header (png refuses
/// its frame bounds before KUI's own size check could).
#[test]
fn a_damaged_png_fails_at_its_decode() {
    let whole = rgba8(4, 3, tile);
    let idat = rgba8_zlib(4, 3, tile);
    // Signature, IHDR, then IDAT's length and tag: its data starts at 41.
    let cut = whole[..41 + idat.len() / 2].to_vec();
    let mut bad_crc = whole;
    bad_crc[41 + idat.len()] ^= 1;
    let header = || ihdr([4, 3], 8, 6, 0);
    let small = apng(
        1,
        vec![fctl(0, [2, 2]), chunk(b"IDAT", &rgba8_zlib(2, 2, tile))],
    );
    let mut plte = chunk(b"PLTE", &[255, 0, 0, 0, 255, 0]);
    *plte.last_mut().unwrap() ^= 1;
    let bad_plte = png_of([2, 1], 8, 3, &[plte], &narrow(&[&[0, 1]]));
    let no_iend = rgba8(4, 3, tile)[..41 + idat.len() + 4].to_vec();
    check_pngs(vec![
        png_case("cut in its IDAT", cut, Expect::FailsDecoding),
        png_case(
            "header only",
            file(header(), &[])[..33].to_vec(),
            Expect::FailsDecoding,
        ),
        png_case("no IDAT", file(header(), &[]), Expect::FailsDecoding),
        png_case(
            "an empty IDAT",
            file(header(), &[chunk(b"IDAT", &[])]),
            Expect::FailsDecoding,
        ),
        png_case("a bad CRC", bad_crc, Expect::FailsDecoding),
        png_case("APNG, small first frame", small, Expect::FailsDecoding),
        png_case("a PLTE with a bad CRC", bad_plte, Expect::FailsDecoding),
        png_case("no IEND", no_iend, Expect::FailsDecoding),
    ]);
}

/// A palette that is not whole RGB entries (png 0.18.1 checks only 3 to
/// 768 bytes, then panics expanding it) fails at its decode, at 8 and 1
/// bits and interlaced, as does a palette image with no palette or with a
/// second one (a critical chunk twice, which [`crate::color_png`]'s guard
/// leans on); a whole palette of 256 entries draws, and a PLTE after the
/// image data changes nothing (KUI stops reading at the chunk after it).
#[test]
fn a_palette_of_part_entries_fails_at_its_decode() {
    let plte = |len: usize| chunk(b"PLTE", &(0..len).map(|n| n as u8).collect::<Vec<_>>());
    let eight = |len: usize| png_of([2, 1], 8, 3, &[plte(len)], &narrow(&[&[0, 1]]));
    let one_bit = |len: usize| png_of([2, 1], 1, 3, &[plte(len)], &narrow(&[&[0b0100_0000]]));
    // 1 × 1, interlaced: only the first Adam7 pass has a pixel.
    let interlaced = |len: usize| {
        file(
            ihdr([1, 1], 8, 3, 1),
            &[plte(len), chunk(b"IDAT", &zlib_stored(&[0, 0]))],
        )
    };
    let fails = |name, png| png_case(name, png, Expect::FailsDecoding);
    check_pngs(vec![
        fails("PLTE of 4 bytes, 8-bit", eight(4)),
        fails("PLTE of 5 bytes, 8-bit", eight(5)),
        fails("PLTE of 7 bytes, 8-bit", eight(7)),
        fails("PLTE of 767 bytes, 8-bit", eight(767)),
        fails("PLTE of 4 bytes, 1-bit", one_bit(4)),
        fails("PLTE of 5 bytes, 1-bit", one_bit(5)),
        fails("PLTE of 7 bytes, 1-bit", one_bit(7)),
        fails("PLTE of 767 bytes, 1-bit", one_bit(767)),
        fails("PLTE of 4 bytes, interlaced", interlaced(4)),
        fails(
            "a palette image with no PLTE",
            png_of([2, 1], 8, 3, &[], &narrow(&[&[0, 1]])),
        ),
        fails(
            "a second PLTE, both whole",
            png_of([2, 1], 8, 3, &[plte(6), plte(6)], &narrow(&[&[0, 1]])),
        ),
        png_case(
            "a whole PLTE of 256 entries",
            png_of([2, 1], 8, 3, &[plte(768)], &narrow(&[&[0, 255]])),
            Expect::Draws(2, 1, vec![[0, 1, 2, 255], [253, 254, 255, 255]]),
        ),
        png_case(
            "a PLTE after the image data",
            file(
                ihdr([2, 1], 8, 3, 0),
                &[
                    plte(6),
                    chunk(b"IDAT", &zlib_stored(&scanlines(&narrow(&[&[0, 1]])))),
                    plte(5),
                ],
            ),
            Expect::Draws(2, 1, vec![[0, 1, 2, 255], [3, 4, 5, 255]]),
        ),
    ]);
}

/// png's error paths fail at the decode, counted, and never panic: a row
/// filter past 4, a stored block whose length and its complement
/// disagree, a chunk length of 0xFFFFFFFF (a tEXt's or an IDAT's runs
/// out of input),
/// an `IHDR` with a bad CRC, and an `eXIf` past png's limit. A PNG of
/// 20 bytes is refused before its decode (its header needs 29). What png
/// does not check is pinned: a bad `IEND` CRC draws (nothing after the
/// image data is read).
#[test]
fn png_error_paths_fail_at_the_decode() {
    let whole = rgba8(2, 1, tile);
    let header = || ihdr([2, 1], 8, 6, 0);
    let rows = [tile(0, 0), tile(1, 0)].concat();
    let filter_5 = file(
        header(),
        &[chunk(b"IDAT", &zlib_stored(&[&[5_u8][..], &rows].concat()))],
    );
    let mut nlen = zlib_stored(&[&[0_u8][..], &rows].concat());
    // The zlib header, the block's first byte, then LEN: NLEN starts at 5.
    nlen[5] ^= 1;
    let len_nlen = file(header(), &[chunk(b"IDAT", &nlen)]);
    let idat = || chunk(b"IDAT", &zlib_stored(&[&[0_u8][..], &rows].concat()));
    // png checks a chunk's length only for IHDR, PLTE, IEND and fcTL. With
    // text ignored, a tEXt takes its skip arm unchecked, and an IDAT is
    // read as it comes: each of that length runs out of input.
    let huge = |tag: &[u8; 4], rest: Vec<Vec<u8>>| {
        let mut huge = u32::MAX.to_be_bytes().to_vec();
        huge.extend_from_slice(tag);
        huge.extend_from_slice(&[0; 16]);
        file(header(), &[vec![huge], rest].concat())
    };
    let mut bad_ihdr = whole.clone();
    // Signature (8), then IHDR's length, tag and 13 bytes: its CRC is at 29.
    bad_ihdr[29] ^= 1;
    // On a 1024 px RGBA image, whose cap (1 MiB) leaves it room.
    let exif = file(
        ihdr([1024; 2], 8, 6, 0),
        &[
            chunk(b"eXIf", &vec![0; DECODER_LIMIT_BYTES * 3 / 2]),
            chunk(b"IDAT", &zlib_zeros(0, 1024 * 4097)),
        ],
    );
    let mut bad_iend = whole.clone();
    *bad_iend.last_mut().unwrap() ^= 1;
    check_pngs(vec![
        png_case("filter 5", filter_5, Expect::FailsDecoding),
        png_case("LEN and NLEN disagree", len_nlen, Expect::FailsDecoding),
        png_case(
            "a tEXt length of 0xFFFFFFFF",
            huge(b"tEXt", vec![idat()]),
            Expect::FailsDecoding,
        ),
        png_case(
            "an IDAT length of 0xFFFFFFFF",
            huge(b"IDAT", Vec::new()),
            Expect::FailsDecoding,
        ),
        png_case("an IHDR with a bad CRC", bad_ihdr, Expect::FailsDecoding),
        png_case("eXIf 1.5 times png's limit", exif, Expect::FailsDecoding),
        png_case("a 20-byte record", whole[..20].to_vec(), Expect::Refused),
        png_case(
            "an IEND with a bad CRC",
            bad_iend,
            Expect::Draws(2, 1, tiles(2, 1)),
        ),
    ]);
}

/// png's memory limit, as [`crate::color_png`] sets it (512 KiB).
const DECODER_LIMIT_BYTES: usize = 512 << 10;

/// PNG streams that draw: data split across IDATs mid-row, Adam7
/// interlacing (one pixel wide too), an APNG's default image (in its
/// animation or apart); an iCCP or zTXt bomb is skipped, bounded.
#[test]
fn png_streams_that_draw() {
    let idat = rgba8_zlib(4, 3, tile);
    let split = file(
        ihdr([4, 3], 8, 6, 0),
        &[chunk(b"IDAT", &idat[..7]), chunk(b"IDAT", &idat[7..])],
    );
    let mut fdat = 2_u32.to_be_bytes().to_vec();
    fdat.extend_from_slice(&rgba8_zlib(4, 3, |_, _| [9, 9, 9, 9]));
    let in_animation = apng(
        2,
        vec![
            fctl(0, [4, 3]),
            chunk(b"IDAT", &idat),
            fctl(1, [4, 3]),
            chunk(b"fdAT", &fdat),
        ],
    );
    let apart = apng(
        1,
        vec![
            chunk(b"IDAT", &idat),
            fctl(0, [4, 3]),
            chunk(b"fdAT", &fdat),
        ],
    );
    let with = |before: Vec<u8>| file(ihdr([4, 3], 8, 6, 0), &[before, chunk(b"IDAT", &idat)]);
    check_pngs(vec![
        png_case(
            "IDAT split mid-row",
            split,
            Expect::Draws(4, 3, tiles(4, 3)),
        ),
        png_case(
            "interlaced, 1 px wide",
            rgba8_interlaced(1, 5, tile),
            Expect::Draws(1, 5, tiles(1, 5)),
        ),
        png_case(
            "interlaced, 9 by 9",
            rgba8_interlaced(9, 9, tile),
            Expect::Draws(9, 9, tiles(9, 9)),
        ),
        png_case("APNG", in_animation, Expect::Draws(4, 3, tiles(4, 3))),
        png_case(
            "APNG, default image apart",
            apart,
            Expect::Draws(4, 3, tiles(4, 3)),
        ),
        png_case(
            "iCCP bomb",
            with(bomb_chunk(b"iCCP", b"icc")),
            Expect::Draws(4, 3, tiles(4, 3)),
        ),
        png_case(
            "zTXt bomb",
            with(bomb_chunk(b"zTXt", b"Comment")),
            Expect::Draws(4, 3, tiles(4, 3)),
        ),
    ]);
}

/// Palette PNGs: a tRNS makes its entries clear or translucent. Where png
/// reads past damage, as libpng does, the case pins it: an index past the
/// palette draws opaque black, and a tRNS with a bad CRC, or longer than
/// the palette, is dropped (the image draws opaque).
#[test]
fn palette_pngs_draw_as_png_reads_them() {
    let plte = chunk(b"PLTE", &[255, 0, 0, 0, 255, 0, 0, 0, 255]);
    let indices = narrow(&[&[0, 1, 2, 1]]);
    let with = |trns: Vec<u8>| png_of([4, 1], 8, 3, &[plte.clone(), trns], &indices);
    let mut bad_trns = chunk(b"tRNS", &[0, 128]);
    *bad_trns.last_mut().unwrap() ^= 1;
    let opaque = vec![
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [0, 255, 0, 255],
    ];
    check_pngs(vec![
        png_case(
            "palette tRNS",
            with(chunk(b"tRNS", &[0, 128])),
            Expect::Draws(
                4,
                1,
                vec![
                    [255, 0, 0, 0],
                    [0, 255, 0, 128],
                    [0, 0, 255, 255],
                    [0, 255, 0, 128],
                ],
            ),
        ),
        // F-772's design registered a failure here; png 0.18 draws an
        // index past PLTE as opaque black (its palette table's default
        // entry), so this pins what png does.
        png_case(
            "palette index past PLTE",
            png_of(
                [2, 1],
                8,
                3,
                std::slice::from_ref(&plte),
                &narrow(&[&[0, 5]]),
            ),
            Expect::Draws(2, 1, vec![[255, 0, 0, 255], [0, 0, 0, 255]]),
        ),
        png_case(
            "a tRNS with a bad CRC",
            with(bad_trns),
            Expect::Draws(4, 1, opaque.clone()),
        ),
        png_case(
            "a tRNS past the palette",
            with(chunk(b"tRNS", &[0, 128, 0, 0])),
            Expect::Draws(4, 1, opaque),
        ),
    ]);
}

/// A face with COLR, CPAL and sbix draws its COLR layers and
/// outlines, never its bitmaps, however malformed.
#[test]
fn a_colr_face_never_draws_its_bitmaps() {
    let hybrid = || {
        let mut tables = tables_of(&super::color_tests::tuffy_with_colr());
        tables.push((
            *b"sbix",
            tuffy_sbix(&[
                ('A', record([0, 0], b"png ", &rgba16(4, 4, |_, _| [0; 4]))),
                (
                    'B',
                    record(
                        [0, 0],
                        b"png ",
                        &file(
                            ihdr([1, 1], 8, 6, 0),
                            &[chunk(b"IDAT", &zlib_bomb(128 << 20))],
                        ),
                    ),
                ),
            ]),
        ));
        font_file(&tables)
    };
    check_all(vec![
        ("COLR glyph", hybrid(), Ask::Char('A'), Expect::Colr),
        ("outline glyph", hybrid(), Ask::Char('B'), Expect::Outline),
    ]);
}

/// A strike of ppem 0 holds nothing: its glyph draws its outline, as if it
/// had no record.
#[test]
fn an_sbix_strike_of_ppem_0_holds_nothing() {
    let mut sbix = tuffy_sbix(&[('A', record([0, 0], b"png ", &rgba8(4, 3, tile)))]);
    // The one strike starts at 12: its ppem is its first two bytes.
    sbix[12..14].copy_from_slice(&0_u16.to_be_bytes());
    check_all(vec![(
        "ppem 0",
        face_of(sbix),
        Ask::Char('A'),
        Expect::Outline,
    )]);
}

/// An sbix table of two strikes over `records`: the first of ppem
/// `first`, the second of 20 ppem.
fn two_strikes(first: u16, records: &[(char, Vec<u8>)]) -> Vec<u8> {
    let one = tuffy_sbix(records);
    // One strike's bytes: everything after the 12-byte header and offset.
    let strike = &one[12..];
    let mut sbix = one[..4].to_vec();
    sbix.extend_from_slice(&2_u32.to_be_bytes());
    let at = 16 + strike.len() as u32;
    sbix.extend_from_slice(&16_u32.to_be_bytes());
    sbix.extend_from_slice(&at.to_be_bytes());
    sbix.extend_from_slice(strike);
    sbix.extend_from_slice(strike);
    sbix[16..18].copy_from_slice(&first.to_be_bytes());
    sbix
}

/// A strike of ppem 0 beside one of 20: the glyph draws from the 20.
#[test]
fn a_strike_of_ppem_0_beside_a_real_one_is_passed_over() {
    let records = [('A', record([0, 0], b"png ", &rgba8(4, 3, tile)))];
    check_all(vec![(
        "ppem 0, then 20",
        face_of(two_strikes(0, &records)),
        Ask::Char('A'),
        Expect::Draws(4, 3, tiles(4, 3)),
    )]);
}

/// Tuffy with a valid CBDT strike over `A` (an 8-bit 4 × 4 ramp at 20
/// ppem, box `[1, -3, 5, 1]`) and an sbix table over `A` holding a 16-bit
/// PNG (which panicked swash's decoder) whose table directory entry
/// `patch` rewrites, as `(offset, length)`.
fn two_tables(patch: impl Fn(u32, u32) -> (u32, u32), maxp: bool) -> Vec<u8> {
    let ramp: Vec<u8> = [0, 85, 170, 255].repeat(4);
    let (cblc, cbdt) = cbdt_tables(&[(20, 8, 'A', 1, small_image(1, 4, 4, &ramp))]);
    let mut tables: Vec<_> = tables_of(TUFFY)
        .into_iter()
        .filter(|(tag, _)| maxp || tag != b"maxp")
        .collect();
    tables.push((*b"CBLC", cblc));
    tables.push((*b"CBDT", cbdt));
    tables.push((
        *b"sbix",
        tuffy_sbix(&[('A', record([0, 0], b"png ", &rgba16(4, 4, |_, _| [0; 4])))]),
    ));
    let mut file = font_file(&tables);
    repoint(&mut file, b"sbix", patch);
    file
}

/// Rewrite the table directory entry of `tag` in the font `file`, as
/// `(offset, length)` from `patch(offset, length)`.
fn repoint(file: &mut [u8], tag: &[u8; 4], patch: impl Fn(u32, u32) -> (u32, u32)) {
    let count = usize::from(u16::from_be_bytes([file[4], file[5]]));
    let entry = (0..count)
        .map(|n| 12 + 16 * n)
        .find(|&at| &file[at..at + 4] == tag)
        .expect("the table's entry");
    let word = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
    let (offset, length) = patch(word(entry + 8), word(entry + 12));
    file[entry + 8..entry + 12].copy_from_slice(&offset.to_be_bytes());
    file[entry + 12..entry + 16].copy_from_slice(&length.to_be_bytes());
}

/// Tuffy with the valid CBDT strike of [`two_tables`] and no sbix, its
/// `CBDT` entry rewritten to `CBLC`'s when `shared`: one offset, which
/// swash reads as an sbix table.
fn one_offset(shared: bool) -> Vec<u8> {
    let ramp: Vec<u8> = [0, 85, 170, 255].repeat(4);
    let (cblc, cbdt) = cbdt_tables(&[(20, 8, 'A', 1, small_image(1, 4, 4, &ramp))]);
    let mut tables = tables_of(TUFFY);
    tables.push((*b"CBLC", cblc));
    tables.push((*b"CBDT", cbdt));
    let mut file = font_file(&tables);
    if shared {
        let count = usize::from(u16::from_be_bytes([file[4], file[5]]));
        let cblc = (0..count)
            .map(|n| 12 + 16 * n)
            .find(|&at| &file[at..at + 4] == b"CBLC")
            .expect("a CBLC entry");
        let word = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
        let (offset, length) = (word(cblc + 8), word(cblc + 12));
        repoint(&mut file, b"CBDT", |_, _| (offset, length));
    }
    file
}

/// swash's pick of a face's colour table, as KUI reads it
/// ([`reads_as_sbix`]): an `sbix` entry (past the file too) is sbix, one
/// at offset 0 is none; with none, `CBLC` and `CBDT` at one offset are
/// sbix, apart they are CBDT.
#[test]
fn the_colour_table_is_picked_by_swash_s_rule() {
    let sbix_of = |file: Vec<u8>| {
        let face = FontRef::from_index(&file, 0).expect("a face");
        reads_as_sbix(&face)
    };
    assert!(!sbix_of(TUFFY.to_vec()), "no colour table");
    assert!(sbix_of(face(&[])), "sbix");
    assert!(!sbix_of(one_offset(false)), "CBLC and CBDT apart");
    assert!(sbix_of(one_offset(true)), "CBLC and CBDT at one offset");
    assert!(sbix_of(two_tables(|offset, length| (offset, length), true)));
    assert!(
        sbix_of(two_tables(|o, _| (o, u32::MAX - o), true)),
        "past the file"
    );
    assert!(!sbix_of(two_tables(|_, length| (0, length), true)), "at 0");
    assert!(
        !sbix_of(two_tables(|o, _| (o, u32::MAX - o + 1), true)),
        "an end that overflows u32"
    );
}

/// Faces where KUI's reading of the table directory and swash's could
/// differ, over a valid CBDT strike: KUI picks sbix or CBDT by swash's own
/// rule, so swash decodes only what KUI located. An sbix entry that runs
/// past the file, one beside no `maxp`, and `CBLC` and `CBDT` at one
/// offset with no sbix are sbix to both; KUI cannot read them, so the
/// face holds no bitmap and its glyphs draw their outlines (with no `maxp`
/// there are none, and nothing draws; swash's CBDT is never asked); an
/// sbix entry at offset 0, or one whose end overflows `u32`, is none to
/// both, and the CBDT strike KUI checked draws.
#[test]
fn kui_and_swash_read_the_same_colour_table() {
    let past_file = two_tables(|offset, _| (offset, u32::MAX - offset), true);
    let no_maxp = two_tables(|offset, length| (offset, length), false);
    let at_zero = two_tables(|_, length| (0, length), true);
    let overflows = two_tables(|offset, _| (offset, u32::MAX - offset + 1), true);
    check_all(vec![
        (
            "CBLC and CBDT at one offset",
            one_offset(true),
            Ask::Char('A'),
            Expect::Outline,
        ),
        (
            "sbix whose end overflows u32",
            overflows,
            Ask::Char('A'),
            Expect::Mask([1, -3, 5, 1]),
        ),
        (
            "sbix past the file",
            past_file,
            Ask::Char('A'),
            Expect::Outline,
        ),
        (
            "sbix with no maxp",
            no_maxp,
            Ask::Char('A'),
            Expect::Nothing,
        ),
        (
            "sbix at offset 0",
            at_zero,
            Ask::Char('A'),
            Expect::Mask([1, -3, 5, 1]),
        ),
    ]);
}

/// The controls: swash's own route over the same records trips the
/// bounds KUI's route keeps (a 16-bit PNG panics; the IDAT bomb passes
/// the memory bound or the wall clock).
#[test]
#[ignore = "a control: swash's route trips the corpus bounds"]
fn swash_s_route_trips_the_bounds() {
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
    let sixteen = face(&[('A', record([0, 0], b"png ", &rgba16(4, 4, |_, _| [0; 4])))]);
    let ended = swash_route(sixteen);
    assert!(matches!(ended, Ended::Panicked), "16 bits: {ended:?}");
    let bomb = face(&[(
        'A',
        record(
            [0, 0],
            b"png ",
            &file(
                ihdr([1, 1], 8, 6, 0),
                &[chunk(b"IDAT", &zlib_bomb(128 << 20))],
            ),
        ),
    )]);
    let ended = swash_route(bomb);
    eprintln!("swash, the IDAT bomb: {ended:?}");
    assert!(
        match ended {
            Ended::Done { peak, .. } => peak > DRAWING,
            Ended::TimedOut => true,
            Ended::Panicked => false,
        },
        "the IDAT bomb: {ended:?}"
    );
}
