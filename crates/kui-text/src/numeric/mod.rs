//! The numeric fast path: a proof, per face, of which price characters
//! shape exactly as they shape alone, and the advance table that places
//! them with no shaping.
//!
//! A price drawn in a [`TextShaping::Numeric`](crate::TextShaping::Numeric)
//! style changes every tick, and shaping it costs a cache miss: a shape
//! and its allocations. For most faces the characters of a price (the
//! [`ALPHABET`]) shape the same in any string as they do alone, so a
//! string's glyphs are its characters' single glyphs placed side by side.
//! A [`NumericFace`] holds those singles for the characters proved safe in
//! one face at one weight, and [`NumericFace::place`] lays a string out
//! from them with cosmic-text's own arithmetic: bit for bit the glyphs the
//! engine's shape would hold, with no shape and no allocation.
//!
//! **"Safe", precisely.** A set `A` of alphabet characters is safe in face
//! `F` when every non-empty string over `A`, shaped by cosmic-text with `F`
//! as its primary face (one line, left to right, no wrap, no ellipsis, no
//! letter spacing), gives exactly one glyph per character, each in `F`
//! with its single glyph id, advance and offsets, covering its own byte,
//! with no fallback face and line metrics that depend on `F` and the size
//! only.
//!
//! The proof has two halves, run once per face off the UI thread
//! ([`table`]):
//!
//! - **The static walk** ([`walk`]) reads the face's tables (cmap, the
//!   GSUB and GPOS lookups harfrust reaches under the numeric features,
//!   GDEF, feature variations at the face's instance, and the AAT tables)
//!   and excludes every character a context-dependent rule could touch.
//! - **The probe** ([`probe`]) shapes every string over the alphabet up to
//!   three characters (7,239) through the engine's own shaping path and
//!   compares each with its singles, field for field. A failure the walk
//!   did not predict is a walker bug.
//!
//! The accepted set is the walk's set, less the fewest characters that
//! clear every probe failure ([`probe::largest_clear_subset`]).
//!
//! **The marks.** A figure's body may also hold a few characters past the
//! alphabet ([`NUMERIC_MARKS`]: `/`, `'`, the two no-break spaces, the
//! Swiss grouping quote and the minus sign, the last four written as codes
//! past 127). A face proves its alphabet when a style first asks for its
//! table (stage one) and each mark the first time a figure holds it (stage
//! two, [`probe::accept_mark`]: the mark beside the accepted characters,
//! 1,181 strings, then beside each mark accepted before it, 122 each, and
//! each two of those, 6 each), so a mark never costs the alphabet a
//! character; the mark's table then replaces the face's, accepted or
//! refused. A face with no glyph for a no-break space draws its space
//! glyph, as harfrust does ([`walk`]).
//!
//! **The digit pitch.** At 1x and 1.25x, up to 24 device pixels, a
//! figure's advances are whole device pixels on both paths, the table's
//! and the shaper's ([`pitch`]), so a figure keeps its place when its
//! table or a mark lands.

mod pitch;
pub(crate) mod probe;
pub(crate) mod table;
pub(crate) mod walk;

#[cfg(test)]
pub(crate) mod tests;

use std::time::Duration;

use cosmic_text::{CacheKey, CacheKeyFlags};

use crate::glyph_key::{GlyphKey, NO_FACE};
use crate::line_face::LineFace;
use crate::raster::FaceKey;

pub(crate) use pitch::{pitched_span, snap_shape};
pub use pitch::{snap_places, snapped_pitch, snaps_digit_pitch};
pub use table::NUMERIC_THREAD;
pub(crate) use table::NumericKey;

/// The characters a price is written in.
///
/// The ten digits, `.`, `,`, `-`, `+`, `%`, `:`, `(`, `)` and the space, in
/// index order. `/` is not one of them (a fraction slash would turn on
/// `frac`): it is a mark ([`NUMERIC_MARKS`]).
pub const ALPHABET: [u8; 19] = *b"0123456789.,-+%:() ";

/// The alphabet's size.
pub(crate) const ALPHABET_LEN: usize = ALPHABET.len();

/// The marks a figure's body may hold besides the [`ALPHABET`].
///
/// Each comes with the code a body writes it as. `/` and `'` are their own
/// bytes; the four past ASCII take the bytes `0x80` to `0x83`. No UTF-8
/// character starts with one of those, and a character past ASCII starts
/// with a lead byte that no table accepts, so text that is not codes never
/// places a mark it does not hold.
///
/// A face proves its alphabet when a style first asks for its table
/// (stage 1) and each mark when a figure first holds it (stage 2), so a
/// face's marks never cost its alphabet a character.
pub const NUMERIC_MARKS: [(u8, char); 6] = [
    (b'/', '/'),
    (b'\'', '\''),
    // NO-BREAK SPACE: grouping in fi, ru and sv, and de_AT's numbers.
    (0x80, '\u{a0}'),
    // NARROW NO-BREAK SPACE: grouping in fr.
    (0x81, '\u{202f}'),
    // RIGHT SINGLE QUOTATION MARK: a Swiss grouping mark.
    (0x82, '\u{2019}'),
    // MINUS SIGN: the minus of fi and sv.
    (0x83, '\u{2212}'),
];

/// The marks' count.
pub(crate) const MARKS_LEN: usize = NUMERIC_MARKS.len();

/// A table's characters by index: the [`ALPHABET`], then the
/// [`NUMERIC_MARKS`]' codes.
pub const NUMERIC_CODES: [u8; 25] = {
    let mut codes = [0; 25];
    let mut i = 0;
    while i < ALPHABET_LEN {
        codes[i] = ALPHABET[i];
        i += 1;
    }
    while i < ALPHABET_LEN + MARKS_LEN {
        codes[i] = NUMERIC_MARKS[i - ALPHABET_LEN].0;
        i += 1;
    }
    codes
};

/// The codes' count.
pub(crate) const CODES_LEN: usize = NUMERIC_CODES.len();

const _: () = assert!(CODES_LEN == ALPHABET_LEN + MARKS_LEN && CODES_LEN <= 32);

/// Marks a byte that is no code in [`INDEX`].
const NOT_IN_ALPHABET: u8 = u8::MAX;

/// Each byte's index in [`NUMERIC_CODES`], or [`NOT_IN_ALPHABET`].
const INDEX: [u8; 256] = {
    let mut index = [NOT_IN_ALPHABET; 256];
    let mut i = 0;
    while i < CODES_LEN {
        // A code held twice would give two characters one index.
        assert!(index[NUMERIC_CODES[i] as usize] == NOT_IN_ALPHABET);
        index[NUMERIC_CODES[i] as usize] = i as u8;
        i += 1;
    }
    index
};

/// Every alphabet character's bit: the characters stage 1 proves.
pub(crate) const ALL: u32 = (1 << ALPHABET_LEN) - 1;

/// Every mark's bit: the characters stage 2 proves, one at a time.
pub(crate) const MARK_BITS: u32 = ((1 << CODES_LEN) - 1) & !ALL;

/// The character code `index` ([`NUMERIC_CODES`]) stands for.
#[must_use]
pub(crate) const fn code_char(index: usize) -> char {
    if index < ALPHABET_LEN {
        ALPHABET[index] as char
    } else {
        NUMERIC_MARKS[index - ALPHABET_LEN].1
    }
}

/// `byte`'s index in [`NUMERIC_CODES`] (an alphabet character's, then a
/// mark's), if it is a code.
#[inline]
#[must_use]
pub(crate) const fn alphabet_index(byte: u8) -> Option<usize> {
    let index = INDEX[byte as usize];
    if index == NOT_IN_ALPHABET {
        None
    } else {
        Some(index as usize)
    }
}

/// The bits of the characters in `bytes` that are codes.
#[must_use]
pub(crate) fn alphabet_bits(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .filter_map(|byte| alphabet_index(*byte))
        .fold(0, |bits, index| bits | 1 << index)
}

/// What the proof found, kept with the table it made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProofDigest {
    /// The characters the face maps to a glyph (cmap).
    pub mapped: u32,
    /// The characters the static walk proved safe.
    pub walk: u32,
    /// The characters the probe's failures took out of the walk's set.
    pub probe_dropped: u32,
    /// Probe strings shaped (7,239 when the walk proved any character).
    pub strings: u32,
    /// Probe strings over the walk's set that failed: walker bugs. A
    /// mark's failures count too (stage 2).
    pub walker_misses: u32,
    /// Strings stage 2 shaped, over every mark proved so far
    /// ([`NumericFace::mark`]). A mark shapes 1,181 beside the whole
    /// alphabet, 122 more for each mark accepted before it, and 6 for each
    /// two of those (the three marks in each order); fewer when the
    /// alphabet lost characters.
    pub mark_strings: u32,
    /// Why the whole face failed closed, if it did.
    pub fail_closed: Option<FailClosed>,
}

/// What one proof cost on the worker ([`NUMERIC_THREAD`]): reported, not
/// gated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProofCost {
    /// Loading the face into the worker's font system.
    pub face: Duration,
    /// The static walk.
    pub walk: Duration,
    /// The probe's shapes.
    pub probe: Duration,
    /// Every mark's proof so far (stage 2): its shapes.
    pub marks: Duration,
    /// Whether the worker ran at utility QoS (macOS only).
    pub utility_qos: bool,
}

/// Why a face has no fast path at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FailClosed {
    /// The face's data did not parse as a font.
    Unreadable,
    /// The face has `morx`: harfrust then applies no GSUB, so the GSUB walk
    /// proves nothing.
    Morx,
    /// A `kerx` (format 1 or 4) or legacy `kern` (format 1) state machine
    /// classes an alphabet glyph.
    KerningStateMachine,
    /// cosmic-text could not load the face, or shaped no character of the
    /// alphabet in it.
    NoFace,
    /// The face draws in colour (colour outlines or bitmaps): its glyphs
    /// raster RGBA, which only the shaping path's colour runs draw.
    ColorFace,
}

/// One placed glyph of a numeric string.
///
/// In cosmic-text's `LayoutGlyph` units: `x` and `w` in pixels at the size
/// placed, the offsets in ems, as cosmic-text stores them. The face,
/// weight and cache-key flags are the [`NumericFace`]'s, with the hinting
/// flag [`NumericFace::locate`] adds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlyphPlace {
    /// The glyph id.
    pub glyph: u16,
    /// The pen position: the sum of the advances before it.
    pub x: f32,
    /// The advance at the size placed.
    pub w: f32,
    /// The horizontal offset, in ems.
    pub x_offset: f32,
    /// The vertical offset, in ems.
    pub y_offset: f32,
}

/// The numeric table of one face at one weight: the alphabet characters
/// proved safe ([`Self::accepted`]) and each one's single glyph. `Copy`,
/// and reading it allocates nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumericFace {
    /// The face, by font-database id, and the weight it draws: a static
    /// face's own, so one table serves every weight its styles ask for
    /// (F-712). A glyph key names the face by its index in the library's
    /// face table instead ([`Self::locate`]).
    pub face: FaceKey,
    /// A bit per [`NUMERIC_CODES`] index: the characters proved safe.
    pub accepted: u32,
    /// The marks' bits decided: accepted or not. The alphabet is decided
    /// whole by stage 1; a mark the walk rejected (or the face lacks) is
    /// decided with it, and any other on its own proof ([`Self::mark`]).
    decided: u32,
    glyph: [u16; CODES_LEN],
    /// `x_advance` in ems, exactly as cosmic-text stores it.
    adv: [f32; CODES_LEN],
    x_off: [f32; CODES_LEN],
    y_off: [f32; CODES_LEN],
    /// The face's ascent and descent in ems, as cosmic-text stores them.
    ascent: f32,
    descent: f32,
    flags: CacheKeyFlags,
    /// The tag of its library's face table and the face's index there,
    /// which its glyph keys carry: set on an engine's copy
    /// ([`Self::placed`]); 0 and `NO_FACE` on the worker's.
    tag: u32,
    index: u16,
    proof: ProofDigest,
    cost: ProofCost,
}

/// What a table knows of one code ([`NumericFace::mark`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MarkStatus {
    /// Proved: the table places it.
    Accepted,
    /// A mark its face has not proved yet: asking for it
    /// ([`TextEngine::numeric_mark`](crate::TextEngine::numeric_mark))
    /// starts its proof, and the table that decides it lands like a new
    /// one.
    Pending,
    /// Not placed by the table: text holding it takes the normal shaper.
    Rejected,
}

/// One character's single shape, as the probe read it from cosmic-text.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Single {
    pub(crate) glyph: u16,
    pub(crate) adv: f32,
    pub(crate) x_off: f32,
    pub(crate) y_off: f32,
}

impl NumericFace {
    /// A table accepting the characters in `accepted` with their `singles`.
    pub(crate) fn new(
        key: NumericKey,
        accepted: u32,
        singles: &[Single; ALPHABET_LEN],
        (ascent, descent): (f32, f32),
        proof: ProofDigest,
    ) -> Self {
        let mut face = Self::rejecting(key, proof);
        debug_assert_eq!(accepted & !ALL, 0, "stage 1 proves the alphabet only");
        face.accepted = accepted & ALL;
        for (index, single) in singles.iter().enumerate() {
            face.glyph[index] = single.glyph;
            face.adv[index] = single.adv;
            face.x_off[index] = single.x_off;
            face.y_off[index] = single.y_off;
        }
        face.ascent = ascent;
        face.descent = descent;
        face
    }

    /// A table accepting nothing: the face has no fast path.
    pub(crate) const fn rejecting(key: NumericKey, proof: ProofDigest) -> Self {
        Self {
            face: key.face,
            accepted: 0,
            // A face with no table takes no mark either.
            decided: MARK_BITS,
            glyph: [0; CODES_LEN],
            adv: [0.0; CODES_LEN],
            x_off: [0.0; CODES_LEN],
            y_off: [0.0; CODES_LEN],
            ascent: 0.0,
            descent: 0.0,
            flags: key.flags,
            tag: 0,
            index: NO_FACE,
            proof,
            cost: ProofCost {
                face: Duration::ZERO,
                walk: Duration::ZERO,
                probe: Duration::ZERO,
                marks: Duration::ZERO,
                utility_qos: false,
            },
        }
    }

    /// This table with its glyphs carrying `flags`: one face's proof
    /// serves its upright and its synthesized-italic styles.
    pub(crate) const fn with_flags(mut self, flags: CacheKeyFlags) -> Self {
        self.flags = flags;
        self
    }

    /// This table with its face at `index` in the face table tagged `tag`.
    pub(crate) const fn placed(mut self, tag: u32, index: u16) -> Self {
        self.tag = tag;
        self.index = index;
        self
    }

    /// This table with what its proof cost.
    pub(crate) const fn with_cost(mut self, cost: ProofCost) -> Self {
        self.cost = cost;
        self
    }

    /// This stage 1 table with the marks the walk proved, `marks`, left to
    /// prove on first use; every other mark is decided, not accepted. A
    /// table accepting no character takes no mark.
    pub(crate) const fn with_walk_marks(mut self, marks: u32) -> Self {
        self.decided = if self.accepted == 0 {
            MARK_BITS
        } else {
            MARK_BITS & !marks
        };
        self
    }

    /// This table with the mark at code index `mark` decided: accepted
    /// with `single` as its single shape, or not with `None`; and `proof`,
    /// the digest that counts its strings.
    pub(crate) const fn with_mark(
        mut self,
        mark: usize,
        single: Option<Single>,
        proof: ProofDigest,
    ) -> Self {
        let bit = 1 << mark;
        self.decided |= bit;
        if let Some(single) = single {
            self.accepted |= bit;
            self.glyph[mark] = single.glyph;
            self.adv[mark] = single.adv;
            self.x_off[mark] = single.x_off;
            self.y_off[mark] = single.y_off;
        }
        self.proof = proof;
        self
    }

    /// What this table knows of `code` ([`NUMERIC_CODES`]): accepted,
    /// rejected, or a mark not proved yet. A byte that is no code is
    /// rejected.
    #[inline]
    #[must_use]
    pub const fn mark(&self, code: u8) -> MarkStatus {
        match alphabet_index(code) {
            Some(index) if self.accepted & (1 << index) != 0 => MarkStatus::Accepted,
            Some(index) if index >= ALPHABET_LEN && self.decided & (1 << index) == 0 => {
                MarkStatus::Pending
            }
            _ => MarkStatus::Rejected,
        }
    }

    /// Whether every mark this table holds is decided.
    pub(crate) const fn marks_decided(&self, marks: u32) -> bool {
        marks & MARK_BITS & !self.decided == 0
    }

    /// The glyph cache-key flags every glyph of this table carries
    /// (synthesized italic, for an italic style in an upright face). A key
    /// also carries the hinting flag of its scale and size
    /// ([`Self::locate`]).
    #[must_use]
    pub const fn flags(&self) -> CacheKeyFlags {
        self.flags
    }

    /// What the proof found.
    #[must_use]
    pub const fn proof(&self) -> ProofDigest {
        self.proof
    }

    /// What the proof cost on the worker.
    #[must_use]
    pub const fn cost(&self) -> ProofCost {
        self.cost
    }

    /// Whether `byte` is an accepted character.
    #[inline]
    #[must_use]
    pub const fn accepts(&self, byte: u8) -> bool {
        match alphabet_index(byte) {
            Some(index) => self.accepted & (1 << index) != 0,
            None => false,
        }
    }

    /// The single glyph of `byte`, if it is an accepted character.
    #[must_use]
    pub const fn glyph(&self, byte: u8) -> Option<u16> {
        match alphabet_index(byte) {
            Some(index) if self.accepted & (1 << index) != 0 => Some(self.glyph[index]),
            _ => None,
        }
    }

    /// Lay `bytes` out at `size` pixels, one [`GlyphPlace`] per byte into
    /// `out`. `bytes` are codes ([`NUMERIC_CODES`]), not UTF-8: a mark is
    /// its one code, and lays out as the engine's shape of its character.
    /// The glyphs are those the engine's shape of the same text in the
    /// proved style at that size (unbounded width, no letter spacing,
    /// single-line: the only styles a table serves) holds, bit for bit. Returns the
    /// line's right edge, the width `measure_buffer` takes for a
    /// single-line style before rounding up (`ShapedText::size` holds its
    /// ceiling).
    ///
    /// `None`, with `out` unspecified, when `bytes` is empty, longer than
    /// `out`, or holds a byte this face did not accept: take the normal
    /// path ([`TextEngine::shape`](crate::TextEngine::shape)).
    ///
    /// cosmic-text's arithmetic, repeated (`cosmic-text-0.19.0/src/shape.rs`,
    /// `layout_to_buffer`): each glyph's width is the fused
    /// `size.mul_add(x_advance, 0.0)`, and the pen starts at `0.0` and adds
    /// each width in order.
    #[inline]
    pub fn place(&self, bytes: &[u8], size: f32, out: &mut [GlyphPlace]) -> Option<f32> {
        if bytes.is_empty() || bytes.len() > out.len() {
            return None;
        }
        let mut x = 0.0_f32;
        let mut right = 0.0_f32;
        for (byte, slot) in bytes.iter().zip(out.iter_mut()) {
            let index = alphabet_index(*byte)?;
            if self.accepted & (1 << index) == 0 {
                return None;
            }
            let w = size.mul_add(self.adv[index], 0.0);
            *slot = GlyphPlace {
                glyph: self.glyph[index],
                x,
                w,
                x_offset: self.x_off[index],
                y_offset: self.y_off[index],
            };
            right = right.max(x + w);
            x += w;
        }
        Some(right)
    }

    /// The key and whole-pixel position (x, then the baseline y) of
    /// `glyph`, placed at `size` ([`Self::place`]) in a line whose baseline
    /// is `line_y` ([`Self::baseline`]): what the engine's shape at `scale`
    /// gives the same glyph (`PositionedGlyph::locate`). `size` is in
    /// device pixels, the style's size times `scale`; with it, `scale`
    /// picks the key's hinting flag as the shape's (F-305: hinted below
    /// 1.5x up to 24 device px, unhinted from 1.5x or past 24 px). Pass the
    /// size the shape is made at, the one [`Self::place`] took: a size
    /// formed another way can fall on the other side of the 24 px edge.
    ///
    /// cosmic-text's arithmetic, repeated (`cosmic-text-0.19.0/src/layout.rs`,
    /// `LayoutGlyph::physical`) at scale 1 and origin `(0, line_y)`, for a
    /// glyph whose `y` is 0, as a placed line's are.
    #[inline]
    #[must_use]
    pub fn locate(
        &self,
        glyph: &GlyphPlace,
        size: f32,
        scale: f32,
        line_y: f32,
    ) -> (GlyphKey, [i32; 2]) {
        // The shape is made at the device size, so cosmic-text places it at
        // scale 1.
        let physical = 1.0_f32;
        let x_offset = size * glyph.x_offset;
        let y_offset = size * glyph.y_offset;
        let (key, x, y) = CacheKey::new(
            self.face.id,
            glyph.glyph,
            size * physical,
            (
                (glyph.x + x_offset).mul_add(physical, 0.0),
                (0.0 - y_offset).mul_add(physical, line_y).trunc(),
            ),
            self.face.weight,
            self.flags | crate::raster::hinting(scale, size),
        );
        (GlyphKey::of(self.tag, self.index, &key), [x, y])
    }

    /// The index of the face in its library's face table that its glyph
    /// keys carry: [`crate::glyph_key::NO_FACE`] on the worker's copy.
    pub(crate) const fn face_index(&self) -> u16 {
        self.index
    }

    /// The baseline of a placed line from its top, for text at `size`
    /// pixels in lines `line_height` pixels tall: the row every line of
    /// this face's styles stands on (`LineFace::baseline`).
    #[must_use]
    pub fn baseline(&self, size: f32, line_height: f32) -> f32 {
        let face = LineFace {
            ascent: self.ascent,
            descent: self.descent,
        };
        // cosmic-text's line top less its vertical scroll: both 0 for a
        // placed line.
        face.baseline(0.0, size, line_height)
    }
}
