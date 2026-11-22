//! A test-only OpenType writer, for the numeric proof's test faces.
//!
//! `write-fonts` is not in the lock (text-lane plan, open point 3), so the
//! faces are written here: `head`, `hhea`, `maxp`, `hmtx`, `cmap` (format
//! 4), `name`, `post`, `OS/2`, `GDEF`, `GSUB`, `GPOS` and, for one face, an
//! empty `morx`. There are no outlines: shaping needs none.
//!
//! Every face maps the price alphabet `0123456789.,-+%:() ` to glyphs 1 to
//! 19 in that order, with proportional digits, and carries ten tabular
//! digits (20 to 29) that `tnum` substitutes. The faces of the plan:
//!
//! - (a) [`Face::A`]: the `tnum` single substitution alone.
//! - (b) [`Face::B`]: (a) plus a `calt` rule, a colon between digits.
//! - (c) [`Face::C`]: (b) plus a `kern` pair, `1` before `1`.
//! - (d) [`Face::D`]: (a) plus a `dist` pair, `1` before `.`.
//! - (e) [`Face::E`]: (a) with `7` and its tabular glyph classed as marks.
//! - (f) [`Face::F`]: (a) plus a `morx` table.
#![allow(dead_code)]

/// The price alphabet, in glyph order from glyph 1.
pub const ALPHABET: &[u8; 19] = b"0123456789.,-+%:() ";

/// The units per em of every test face.
pub const UPEM: u16 = 1_000;

/// The glyph of an alphabet byte.
pub fn glyph(byte: u8) -> u16 {
    1 + ALPHABET
        .iter()
        .position(|known| *known == byte)
        .expect("an alphabet byte") as u16
}

/// The tabular glyph of a digit.
pub fn tabular(digit: u8) -> u16 {
    20 + u16::from(digit - b'0')
}

/// The colon `calt` puts between digits.
pub const COLON_ALT: u16 = 30;

/// The glyphs in every face: `.notdef`, the alphabet, ten tabular digits,
/// the alternate colon.
pub const GLYPHS: u16 = 31;

/// The test faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    A,
    B,
    C,
    D,
    E,
    F,
}

impl Face {
    /// Every face, in plan order.
    pub const ALL: [Self; 6] = [Self::A, Self::B, Self::C, Self::D, Self::E, Self::F];

    /// The family name the face carries.
    pub const fn family(self) -> &'static str {
        match self {
            Self::A => "Kui Numeric A",
            Self::B => "Kui Numeric B",
            Self::C => "Kui Numeric C",
            Self::D => "Kui Numeric D",
            Self::E => "Kui Numeric E",
            Self::F => "Kui Numeric F",
        }
    }

    /// The face's font file.
    pub fn data(self) -> Vec<u8> {
        let mut font = Font::new(self.family());
        let digits: Vec<u16> = (b'0'..=b'9').map(glyph).collect();
        let tabulars: Vec<u16> = (b'0'..=b'9').map(tabular).collect();
        let mut gsub = Layout::default();
        let tnum = gsub.lookup(
            1,
            0,
            single_subst(
                &(b'0'..=b'9')
                    .map(|digit| (glyph(digit), tabular(digit)))
                    .collect::<Vec<_>>(),
            ),
        );
        gsub.feature(*b"tnum", &[tnum]);
        let mut gpos = Layout::default();
        match self {
            Self::A | Self::E | Self::F => {}
            Self::B | Self::C => {
                let colon = gsub.lookup(1, 0, single_subst(&[(glyph(b':'), COLON_ALT)]));
                let all_digits: Vec<u16> = digits.iter().chain(&tabulars).copied().collect();
                let rule = gsub.lookup(
                    6,
                    0,
                    chain_context3(
                        &[&all_digits],
                        &[&[glyph(b':')]],
                        &[&all_digits],
                        &[(0, colon)],
                    ),
                );
                gsub.feature(*b"calt", &[rule]);
                if self == Self::C {
                    let ones = [glyph(b'1'), tabular(b'1')];
                    let pairs: Vec<(u16, u16, i16)> = ones
                        .iter()
                        .flat_map(|first| ones.iter().map(move |second| (*first, *second, -50)))
                        .collect();
                    let kern = gpos.lookup(2, 0, pair_pos1(&pairs));
                    gpos.feature(*b"kern", &[kern]);
                }
            }
            Self::D => {
                let pairs = [
                    (glyph(b'1'), glyph(b'.'), -30),
                    (tabular(b'1'), glyph(b'.'), -30),
                ];
                let dist = gpos.lookup(2, 0, pair_pos1(&pairs));
                gpos.feature(*b"dist", &[dist]);
            }
        }
        font.gsub = Some(gsub);
        if !gpos.lookups.is_empty() {
            font.gpos = Some(gpos);
        }
        if self == Self::E {
            for gid in [glyph(b'7'), tabular(b'7')] {
                font.classes[usize::from(gid)] = 3;
            }
        }
        font.morx = self == Self::F;
        font.build()
    }
}

/// One face to write.
pub struct Font {
    pub family: &'static str,
    /// Each glyph's advance.
    pub advances: Vec<u16>,
    /// Each glyph's GDEF class (1 base, 2 ligature, 3 mark, 4 component).
    pub classes: Vec<u16>,
    /// Each mapped character's glyph.
    pub cmap: Vec<(u16, u16)>,
    pub gsub: Option<Layout>,
    pub gpos: Option<Layout>,
    pub morx: bool,
}

impl Font {
    /// The alphabet's glyphs with distinct advances, all base glyphs, no
    /// layout table.
    pub fn new(family: &'static str) -> Self {
        let mut advances = vec![500_u16; usize::from(GLYPHS)];
        for (index, byte) in ALPHABET.iter().enumerate() {
            advances[1 + index] = match byte {
                b'0'..=b'9' => 500 + 13 * u16::from(byte - b'0'),
                b'.' => 250,
                b',' => 260,
                b'-' => 333,
                b'+' => 584,
                b'%' => 800,
                b':' => 270,
                b'(' => 340,
                b')' => 341,
                _ => 280,
            };
        }
        for digit in b'0'..=b'9' {
            advances[usize::from(tabular(digit))] = 620;
        }
        advances[usize::from(COLON_ALT)] = 271;
        let mut classes = vec![1_u16; usize::from(GLYPHS)];
        classes[0] = 0;
        Self {
            family,
            advances,
            classes,
            cmap: ALPHABET
                .iter()
                .map(|byte| (u16::from(*byte), glyph(*byte)))
                .collect(),
            gsub: None,
            gpos: None,
            morx: false,
        }
    }

    /// The font file.
    pub fn build(&self) -> Vec<u8> {
        let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"head", self.head()),
            (*b"hhea", self.hhea()),
            (*b"maxp", self.maxp()),
            (*b"hmtx", self.hmtx()),
            (*b"cmap", self.cmap_table()),
            (*b"name", self.name()),
            (*b"post", post()),
            (*b"OS/2", os2()),
            (*b"GDEF", self.gdef()),
        ];
        if let Some(gsub) = &self.gsub {
            tables.push((*b"GSUB", gsub.table()));
        }
        if let Some(gpos) = &self.gpos {
            tables.push((*b"GPOS", gpos.table()));
        }
        if self.morx {
            // Version 2, no chain: present is enough to fail closed.
            tables.push((*b"morx", [u16(2), u16(0), u32(0)].concat()));
        }
        sfnt(tables)
    }

    fn head(&self) -> Vec<u8> {
        [
            u32(0x0001_0000), // version
            u32(0x0001_0000), // fontRevision
            u32(0),           // checksumAdjustment, set by `sfnt`
            u32(0x5F0F_3CF5), // magicNumber
            u16(0),           // flags
            u16(UPEM),
            vec![0; 16], // created, modified
            i16(0),
            i16(-200),
            i16(1_000),
            i16(800), // xMin, yMin, xMax, yMax
            u16(0),   // macStyle
            u16(8),   // lowestRecPPEM
            i16(2),   // fontDirectionHint
            i16(0),   // indexToLocFormat
            i16(0),   // glyphDataFormat
        ]
        .concat()
    }

    fn hhea(&self) -> Vec<u8> {
        let max = self.advances.iter().copied().max().unwrap_or(0);
        [
            u32(0x0001_0000),
            i16(800),  // ascender
            i16(-200), // descender
            i16(0),    // lineGap
            u16(max),
            i16(0),
            i16(0),
            i16(max as i16), // minLeftSideBearing, minRightSideBearing, xMaxExtent
            i16(1),
            i16(0),
            i16(0), // caretSlopeRise, caretSlopeRun, caretOffset
            vec![0; 8],
            i16(0), // metricDataFormat
            u16(self.advances.len() as u16),
        ]
        .concat()
    }

    fn maxp(&self) -> Vec<u8> {
        [u32(0x0000_5000), u16(self.advances.len() as u16)].concat()
    }

    fn hmtx(&self) -> Vec<u8> {
        self.advances
            .iter()
            .flat_map(|advance| [u16(*advance), i16(0)].concat())
            .collect()
    }

    fn cmap_table(&self) -> Vec<u8> {
        let mut map = self.cmap.clone();
        map.sort_unstable();
        let mut ends = Vec::new();
        let mut starts = Vec::new();
        let mut deltas = Vec::new();
        for (code, gid) in &map {
            ends.push(*code);
            starts.push(*code);
            deltas.push(gid.wrapping_sub(*code));
        }
        ends.push(0xFFFF);
        starts.push(0xFFFF);
        deltas.push(1);
        let segments = ends.len() as u16;
        let search = 2 * (1_u16 << segments.ilog2());
        let mut subtable = [
            u16(4),
            u16(0), // length, set below
            u16(0), // language
            u16(segments * 2),
            u16(search),
            u16((search / 2).trailing_zeros() as u16),
            u16(segments * 2 - search),
        ]
        .concat();
        subtable.extend(ends.iter().flat_map(|v| u16(*v)));
        subtable.extend(u16(0));
        subtable.extend(starts.iter().flat_map(|v| u16(*v)));
        subtable.extend(deltas.iter().flat_map(|v| u16(*v)));
        subtable.extend((0..segments).flat_map(|_| u16(0)));
        let length = subtable.len() as u16;
        subtable[2..4].copy_from_slice(&length.to_be_bytes());
        [u16(0), u16(1), u16(3), u16(1), u32(12), subtable].concat()
    }

    fn name(&self) -> Vec<u8> {
        let postscript: String = self.family.chars().filter(|c| *c != ' ').collect();
        let full = format!("{} Regular", self.family);
        let names: [(u16, &str); 4] = [
            (1, self.family),
            (2, "Regular"),
            (4, &full),
            (6, &postscript),
        ];
        let mut strings = Vec::new();
        let mut records = Vec::new();
        for (id, text) in names {
            let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            records.extend(
                [
                    u16(3),
                    u16(1),
                    u16(0x0409),
                    u16(id),
                    u16(encoded.len() as u16),
                    u16(strings.len() as u16),
                ]
                .concat(),
            );
            strings.extend(encoded);
        }
        [
            u16(0),
            u16(names.len() as u16),
            u16(6 + 12 * names.len() as u16),
            records,
            strings,
        ]
        .concat()
    }

    fn gdef(&self) -> Vec<u8> {
        let mut ranges: Vec<(u16, u16, u16)> = Vec::new();
        for (gid, class) in self.classes.iter().enumerate() {
            let gid = gid as u16;
            match ranges.last_mut() {
                Some((_, end, known)) if *known == *class && *end + 1 == gid => *end = gid,
                _ if *class != 0 => ranges.push((gid, gid, *class)),
                _ => {}
            }
        }
        let mut class_def = [u16(2), u16(ranges.len() as u16)].concat();
        for (start, end, class) in ranges {
            class_def.extend([u16(start), u16(end), u16(class)].concat());
        }
        [u16(1), u16(0), u16(12), u16(0), u16(0), u16(0), class_def].concat()
    }
}

fn post() -> Vec<u8> {
    [
        u32(0x0003_0000),
        u32(0), // italicAngle
        i16(-100),
        i16(50), // underlinePosition, underlineThickness
        u32(0),  // isFixedPitch
        vec![0; 16],
    ]
    .concat()
}

fn os2() -> Vec<u8> {
    [
        u16(4),   // version
        i16(500), // xAvgCharWidth
        u16(400), // usWeightClass
        u16(5),   // usWidthClass
        u16(0),   // fsType
        vec![0; 16],
        i16(50),
        i16(250), // yStrikeoutSize, yStrikeoutPosition
        i16(0),   // sFamilyClass
        vec![0; 10],
        u32(1),
        u32(0),
        u32(0),
        u32(0), // ulUnicodeRange1..4
        b"KUI ".to_vec(),
        u16(0x40), // fsSelection: REGULAR
        u16(0x20),
        u16(0x3A),
        i16(800),
        i16(-200),
        i16(0), // sTypoAscender, sTypoDescender, sTypoLineGap
        u16(800),
        u16(200), // usWinAscent, usWinDescent
        u32(1),
        u32(0), // ulCodePageRange1..2
        i16(500),
        i16(700), // sxHeight, sCapHeight
        u16(0),
        u16(0x20),
        u16(2), // usDefaultChar, usBreakChar, usMaxContext
    ]
    .concat()
}

/// A GSUB or GPOS table: its lookups and the features that reach them,
/// all under `DFLT`'s default language system.
#[derive(Default)]
pub struct Layout {
    /// (type, flag, one subtable).
    pub lookups: Vec<(u16, u16, Vec<u8>)>,
    pub features: Vec<([u8; 4], Vec<u16>)>,
}

impl Layout {
    /// Add a lookup of `kind` with `flag` and one subtable; returns its
    /// index.
    pub fn lookup(&mut self, kind: u16, flag: u16, subtable: Vec<u8>) -> u16 {
        self.lookups.push((kind, flag, subtable));
        self.lookups.len() as u16 - 1
    }

    /// Add the feature `tag` reaching `lookups`.
    pub fn feature(&mut self, tag: [u8; 4], lookups: &[u16]) {
        self.features.push((tag, lookups.to_vec()));
    }

    fn table(&self) -> Vec<u8> {
        let mut features = self.features.clone();
        features.sort_by_key(|(tag, _)| *tag);
        let count = features.len() as u16;
        // ScriptList: DFLT, whose default language system takes every feature.
        let mut langsys = [u16(0), u16(0xFFFF), u16(count)].concat();
        langsys.extend((0..count).flat_map(u16));
        let script = [u16(4), u16(0), langsys].concat();
        let scripts = [u16(1), b"DFLT".to_vec(), u16(8), script].concat();
        // FeatureList.
        let mut list = u16(count);
        let mut bodies = Vec::new();
        let header = 2 + 6 * usize::from(count);
        for (tag, lookups) in &features {
            list.extend(tag);
            list.extend(u16((header + bodies.len()) as u16));
            bodies.extend([u16(0), u16(lookups.len() as u16)].concat());
            bodies.extend(lookups.iter().flat_map(|index| u16(*index)));
        }
        list.extend(bodies);
        // LookupList.
        let lookups: Vec<Vec<u8>> = self
            .lookups
            .iter()
            .map(|(kind, flag, subtable)| {
                [u16(*kind), u16(*flag), u16(1), u16(8), subtable.clone()].concat()
            })
            .collect();
        let lookup_list = offsets_then(&lookups);
        let script_at = 10;
        let feature_at = script_at + scripts.len();
        let lookup_at = feature_at + list.len();
        [
            u16(1),
            u16(0),
            u16(script_at as u16),
            u16(feature_at as u16),
            u16(lookup_at as u16),
            scripts,
            list,
            lookup_list,
        ]
        .concat()
    }
}

/// A count, then a 16-bit offset to each part, then the parts.
fn offsets_then(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = u16(parts.len() as u16);
    let mut at = 2 + 2 * parts.len();
    for part in parts {
        out.extend(u16(at as u16));
        at += part.len();
    }
    for part in parts {
        out.extend(part);
    }
    out
}

/// A format 1 coverage of `glyphs`.
pub fn coverage(glyphs: &[u16]) -> Vec<u8> {
    let mut glyphs = glyphs.to_vec();
    glyphs.sort_unstable();
    glyphs.dedup();
    let mut out = [u16(1), u16(glyphs.len() as u16)].concat();
    out.extend(glyphs.iter().flat_map(|glyph| u16(*glyph)));
    out
}

/// A format 2 single substitution of `(from, to)` pairs.
pub fn single_subst(pairs: &[(u16, u16)]) -> Vec<u8> {
    let mut pairs = pairs.to_vec();
    pairs.sort_unstable();
    let from: Vec<u16> = pairs.iter().map(|(from, _)| *from).collect();
    let header = 6 + 2 * pairs.len();
    let mut out = [u16(2), u16(header as u16), u16(pairs.len() as u16)].concat();
    out.extend(pairs.iter().flat_map(|(_, to)| u16(*to)));
    out.extend(coverage(&from));
    out
}

/// A format 3 chained context rule: one coverage per position, and
/// `(sequence index, lookup index)` records.
pub fn chain_context3(
    backtrack: &[&[u16]],
    input: &[&[u16]],
    lookahead: &[&[u16]],
    records: &[(u16, u16)],
) -> Vec<u8> {
    let positions = backtrack.len() + input.len() + lookahead.len();
    let header = 2 + 2 * 3 + 2 * positions + 2 + 4 * records.len();
    let mut coverages = Vec::new();
    let mut offsets = |glyph_sets: &[&[u16]]| -> Vec<u8> {
        let mut out = u16(glyph_sets.len() as u16);
        for glyphs in glyph_sets {
            out.extend(u16((header + coverages.len()) as u16));
            coverages.extend(coverage(glyphs));
        }
        out
    };
    let mut out = u16(3);
    out.extend(offsets(backtrack));
    out.extend(offsets(input));
    out.extend(offsets(lookahead));
    out.extend(u16(records.len() as u16));
    for (sequence, lookup) in records {
        out.extend([u16(*sequence), u16(*lookup)].concat());
    }
    out.extend(coverages);
    out
}

/// A format 1 pair adjustment of `(first, second, x advance of the first)`.
pub fn pair_pos1(pairs: &[(u16, u16, i16)]) -> Vec<u8> {
    let mut firsts: Vec<u16> = pairs.iter().map(|(first, _, _)| *first).collect();
    firsts.sort_unstable();
    firsts.dedup();
    let sets: Vec<Vec<u8>> = firsts
        .iter()
        .map(|first| {
            let mut records: Vec<(u16, i16)> = pairs
                .iter()
                .filter(|(known, _, _)| known == first)
                .map(|(_, second, value)| (*second, *value))
                .collect();
            records.sort_unstable();
            let mut set = u16(records.len() as u16);
            for (second, value) in records {
                set.extend([u16(second), i16(value)].concat());
            }
            set
        })
        .collect();
    let header = 10 + 2 * sets.len();
    let body: usize = sets.iter().map(Vec::len).sum();
    let mut out = [
        u16(1),
        u16((header + body) as u16), // coverage, after the sets
        u16(0x0004),                 // valueFormat1: XAdvance
        u16(0),                      // valueFormat2
        u16(sets.len() as u16),
    ]
    .concat();
    let mut at = header;
    for set in &sets {
        out.extend(u16(at as u16));
        at += set.len();
    }
    for set in sets {
        out.extend(set);
    }
    out.extend(coverage(&firsts));
    out
}

/// The font file: a table directory, then each table padded to 4 bytes,
/// with checksums and `head`'s checksum adjustment.
fn sfnt(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let power = 1_u16 << count.ilog2();
    let mut out = [
        u32(0x0001_0000),
        u16(count),
        u16(power * 16),
        u16(power.trailing_zeros() as u16),
        u16(count * 16 - power * 16),
    ]
    .concat();
    let mut at = 12 + 16 * tables.len();
    let mut head_at = None;
    let mut body = Vec::new();
    for (tag, data) in &tables {
        if tag == b"head" {
            head_at = Some(at);
        }
        out.extend(tag);
        out.extend(u32(checksum(data)));
        out.extend(u32(at as u32));
        out.extend(u32(data.len() as u32));
        let mut padded = data.clone();
        padded.resize(data.len().div_ceil(4) * 4, 0);
        at += padded.len();
        body.extend(padded);
    }
    out.extend(body);
    if let Some(head) = head_at {
        let adjustment = 0xB1B0_AFBA_u32.wrapping_sub(checksum(&out));
        out[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    out
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0_u32, |sum, chunk| {
        let mut word = [0_u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

fn u16(value: u16) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn i16(value: i16) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn u32(value: u32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}
