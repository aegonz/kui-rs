//! The static walk: which alphabet characters no context-dependent rule of
//! a face can touch, read from its tables as harfrust would apply them.
//!
//! harfrust 0.5.2 shapes a word of only figures and punctuation with no
//! script of its own (`UNKNOWN`), so its script tag is `zzzz`, which no face
//! carries: GSUB and GPOS each fall back to `DFLT`, then `dflt`, then `latn`
//! (`ScriptList::select`, harfbuzz's `hb_ot_layout_table_select_script`).
//! cosmic-text sets no language, so the language system is the one tagged
//! `dflt`, else the script's default (`hb/ot/mod.rs`, `select_script_language`
//! and `langsys`). The features are harfrust's defaults for a horizontal,
//! left-to-right run with the default shaper ([`HARFRUST_DEFAULT_FEATURES`],
//! `hb/ot_shape.rs`, `collect_features`) under the style's own switches,
//! plus the language system's required feature. `frac`, `numr` and `dnom`
//! are allocated but never set on alphabet glyphs (only around U+2044).
//!
//! Every character starts at its cmap glyph and follows the reached lookups
//! in harfrust's order. A rule binds the characters it can change:
//!
//! - GSUB single substitution, and alternate at value 1, move the glyph:
//!   context-free, so the single shape holds the result.
//! - Multiple, ligature, contextual, chained and reverse-chaining rules
//!   that can match a sequence of the characters' glyphs exclude the
//!   characters at their input positions. So do alternates under `rand`.
//! - GPOS single adjustment folds into the single shape. Pair (with a
//!   non-null value), cursive, mark, contextual and chained rules exclude
//!   the characters at their input positions on the same rule.
//! - GDEF: a glyph classed as a mark or a ligature, or one a reached lookup
//!   would skip (it ignores base glyphs), excludes its character.
//! - Feature variations are evaluated at the face's instance, as harfrust
//!   does (none at the default instance).
//! - `morx` fails the face closed: harfrust then applies no GSUB. A `kerx`
//!   (format 1 or 4) or `kern` (format 1) state machine that classes an
//!   alphabet glyph fails it closed too; their other formats are inert
//!   with `kern` off.
//!
//! A pass excludes characters; passes repeat on the characters left until
//! one excludes none, because removing a character can disable a context.
//! The last pass then matched no context-dependent rule at all, so every
//! remaining character's glyph is context-free: the walk is sound.
//!
//! The marks ([`NUMERIC_MARKS`](super::NUMERIC_MARKS)) are walked after
//! the alphabet, one at a time, each in one more pass beside the
//! alphabet's safe characters and the marks taken before it: a mark is
//! safe when that pass excludes nothing, so a mark never costs the
//! alphabet a character. A face without U+00A0 or U+202F still draws it:
//! harfrust's normalizer takes the space's glyph for an unmapped Unicode
//! space (`ot_shape_normalize.rs`, `decompose_current_character`), and its
//! fallback pass halves a narrow space's advance, which the probe's single
//! shape holds. The walk maps those two to the space's glyph the same way.

use read_fonts::tables::gdef::Gdef;
use read_fonts::tables::gpos::{
    AnchorTable, PairPos, PositionLookup, PositionSubtables, ValueRecord,
};
use read_fonts::tables::gsub::{SingleSubst, SubstitutionLookup, SubstitutionSubtables};
use read_fonts::tables::layout::{
    ChainedSequenceContext, ClassDef, Condition, CoverageTable, Feature, FeatureList,
    FeatureVariations, LangSys, ScriptList, SequenceContext,
};
use read_fonts::types::{F2Dot14, GlyphId, GlyphId16, Tag};
use read_fonts::{FontRef, ReadError, TableProvider};

use super::{ALPHABET_LEN, CODES_LEN, FailClosed, code_char};

/// harfrust 0.5.2's features for a horizontal, left-to-right run under the
/// default shaper, in the order `collect_features` adds them, each with
/// whether it is on by default (`enable_feature`, or `add_feature` with
/// `F_GLOBAL`). `frac`, `numr` and `dnom` are added but not global: their
/// masks are set only around U+2044, which the alphabet lacks. `trak`,
/// `Harf`, `HARF`, `Buzz` and `BUZZ` are dummies for no OpenType feature a
/// face is expected to carry, but a face that names them gets them.
/// `the_default_feature_list_matches_harfrust` holds this list to the
/// locked source.
pub const HARFRUST_DEFAULT_FEATURES: [(&[u8; 4], bool); 26] = [
    (b"rvrn", true),
    (b"ltra", true),
    (b"ltrm", true),
    (b"frac", false),
    (b"numr", false),
    (b"dnom", false),
    (b"rand", true),
    (b"trak", true),
    (b"Harf", true),
    (b"HARF", true),
    (b"Buzz", true),
    (b"BUZZ", true),
    (b"abvm", true),
    (b"blwm", true),
    (b"ccmp", true),
    (b"locl", true),
    (b"mark", true),
    (b"mkmk", true),
    (b"rlig", true),
    (b"calt", true),
    (b"clig", true),
    (b"curs", true),
    (b"dist", true),
    (b"kern", true),
    (b"liga", true),
    (b"rclt", true),
];

/// GSUB's first stage holds `rvrn` alone: harfrust pauses after it.
const FIRST_STAGE: Tag = Tag::new(b"rvrn");

/// The script tag harfrust asks for: `UNKNOWN`'s ISO 15924 tag.
const UNKNOWN_SCRIPT: Tag = Tag::new(b"zzzz");

/// The language-system tag harfrust tries before a script's default.
const DEFAULT_LANGUAGE: Tag = Tag::new(b"dflt");

/// `rand`: its alternates are random.
const RAND: Tag = Tag::new(b"rand");

/// The features a shape runs with: harfrust's defaults with a style's
/// switches applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkFeatures {
    /// Each feature on every glyph.
    on: Vec<Tag>,
    /// The features harfrust's map holds for the glyphs a range sets
    /// (`frac`, `numr`, `dnom`): on no alphabet glyph, but they still
    /// stage a required feature of their tag.
    ranged: Vec<Tag>,
}

impl WalkFeatures {
    /// harfrust's defaults with `switches` (tag, value) applied, as
    /// cosmic-text hands a style's features to harfrust: a value of 0 turns
    /// a feature off, any other value turns it on globally.
    #[must_use]
    pub fn with(switches: &[([u8; 4], u32)]) -> Self {
        let mut on: Vec<Tag> = HARFRUST_DEFAULT_FEATURES
            .iter()
            .filter(|(_, global)| *global)
            .map(|(tag, _)| Tag::new(tag))
            .collect();
        let mut ranged: Vec<Tag> = HARFRUST_DEFAULT_FEATURES
            .iter()
            .filter(|(_, global)| !*global)
            .map(|(tag, _)| Tag::new(tag))
            .collect();
        for (tag, value) in switches {
            let tag = Tag::new(tag);
            on.retain(|known| *known != tag);
            ranged.retain(|known| *known != tag);
            if *value != 0 {
                on.push(tag);
            }
        }
        Self { on, ranged }
    }

    /// The numeric style's features ([`crate::style::NUMERIC_FEATURES`]).
    #[must_use]
    pub fn numeric() -> Self {
        Self::with(&crate::style::NUMERIC_FEATURES)
    }

    /// The advanced style's features: harfrust's defaults.
    #[cfg(test)]
    #[must_use]
    pub fn advanced() -> Self {
        Self::with(&[])
    }

    /// Whether `tag` is on.
    #[must_use]
    pub fn is_on(&self, tag: Tag) -> bool {
        self.on.contains(&tag)
    }

    /// Whether harfrust's feature map holds `tag` with a non-zero value,
    /// on every glyph or on a range's: a required feature of that tag
    /// takes its stage (`hb/ot_map.rs`, `compile`).
    fn mapped(&self, tag: Tag) -> bool {
        self.is_on(tag) || self.ranged.contains(&tag)
    }

    /// `kern` is on: the AAT kerning formats that read the kern mask apply.
    fn kerning(&self) -> bool {
        self.is_on(Tag::new(b"kern"))
    }
}

/// What the walk found for one face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkReport {
    /// The alphabet characters the cmap maps to a glyph.
    pub mapped: u32,
    /// The alphabet characters proved safe.
    pub safe: u32,
    /// The marks proved safe beside them, by their bits past the
    /// alphabet's ([`NUMERIC_CODES`](super::NUMERIC_CODES)).
    pub marks: u32,
    /// Each code's glyph after every reached single substitution: the
    /// glyph its single shape must hold.
    pub glyphs: [u16; CODES_LEN],
    /// Why the face failed closed, if it did.
    pub fail_closed: Option<FailClosed>,
    /// Passes until one excluded nothing.
    pub passes: u32,
}

/// Walk the face at `index` in `data`, at the normalized `coords` of its
/// instance, under `features`.
#[must_use]
pub fn walk(data: &[u8], index: u32, coords: &[F2Dot14], features: &WalkFeatures) -> WalkReport {
    let Ok(font) = FontRef::from_index(data, index) else {
        return failed(0, FailClosed::Unreadable);
    };
    Walker::new(&font, coords, features).run()
}

fn failed(mapped: u32, why: FailClosed) -> WalkReport {
    WalkReport {
        mapped,
        fail_closed: Some(why),
        ..WalkReport::default()
    }
}

/// One table's reached lookups, in the order harfrust applies them.
struct Reached {
    /// Lookup indices per stage, each stage sorted and without duplicates.
    stages: Vec<Vec<u16>>,
    /// Lookups reached through `rand`.
    random: Vec<u16>,
}

/// Glyph props as harfbuzz keeps them (`_hb_ot_layout_set_glyph_props`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Props {
    Unclassified,
    Base,
    Ligature,
    Mark,
    Component,
}

struct Walker<'a> {
    font: &'a FontRef<'a>,
    coords: &'a [F2Dot14],
    features: &'a WalkFeatures,
    gdef: Option<Gdef<'a>>,
    /// The GDEF glyph classes, when GDEF has them; else harfrust
    /// synthesizes classes from Unicode, which makes every alphabet
    /// character a base glyph.
    classes: Option<ClassDef<'a>>,
}

/// The characters a pass works on: each live character's current glyph.
#[derive(Clone, Copy)]
struct Glyphs {
    live: u32,
    glyph: [GlyphId; CODES_LEN],
}

impl Glyphs {
    fn iter(&self) -> impl Iterator<Item = (usize, GlyphId)> + '_ {
        (0..CODES_LEN)
            .filter(|index| self.live & (1 << index) != 0)
            .map(|index| (index, self.glyph[index]))
    }

    /// The live characters whose glyph `matches`.
    fn matching(&self, mut matches: impl FnMut(GlyphId) -> bool) -> u32 {
        self.iter()
            .filter(|(_, glyph)| matches(*glyph))
            .fold(0, |bits, (index, _)| bits | 1 << index)
    }

    fn covered(&self, coverage: &CoverageTable) -> u32 {
        self.matching(|glyph| coverage.get(glyph).is_some())
    }

    fn in_class(&self, classes: &ClassDef, class: u16) -> u32 {
        self.matching(|glyph| classes.get(glyph) == class)
    }

    fn is(&self, wanted: GlyphId16) -> u32 {
        self.matching(|glyph| glyph == GlyphId::from(wanted))
    }
}

/// The result of reading one table's rules over a pass's glyphs.
type Excluded = Result<u32, ReadError>;

impl<'a> Walker<'a> {
    fn new(font: &'a FontRef<'a>, coords: &'a [F2Dot14], features: &'a WalkFeatures) -> Self {
        let gdef = font.gdef().ok();
        let classes = gdef
            .as_ref()
            .and_then(|gdef| gdef.glyph_class_def())
            .and_then(Result::ok);
        Self {
            font,
            coords,
            features,
            gdef,
            classes,
        }
    }

    fn run(&self) -> WalkReport {
        let mut start = Glyphs {
            live: 0,
            glyph: [GlyphId::NOTDEF; CODES_LEN],
        };
        // The marks the face draws, walked after the alphabet.
        let mut marks = 0_u32;
        if let Ok(cmap) = self.font.cmap() {
            let nominal = |c: char| {
                cmap.map_codepoint(c)
                    .filter(|glyph| *glyph != GlyphId::NOTDEF)
            };
            let space = nominal(' ');
            for index in 0..CODES_LEN {
                let c = code_char(index);
                let fallback = matches!(c, '\u{a0}' | '\u{202f}')
                    .then_some(space)
                    .flatten();
                if let Some(glyph) = nominal(c).or(fallback) {
                    start.glyph[index] = glyph;
                    if index < ALPHABET_LEN {
                        start.live |= 1 << index;
                    } else {
                        marks |= 1 << index;
                    }
                }
            }
        }
        let mapped = start.live;
        // Present at all: harfrust then applies no GSUB.
        if self.font.table_data(Tag::new(b"morx")).is_some() {
            return failed(mapped, FailClosed::Morx);
        }
        let Ok((gsub, gpos)) = self.reached() else {
            return failed(mapped, FailClosed::Unreadable);
        };
        let mut passes = 0;
        loop {
            passes += 1;
            let pass = self.pass(start, gsub.as_ref(), gpos.as_ref());
            let (excluded, glyphs) = match pass {
                Ok(pass) => pass,
                Err(why) => return failed(mapped, why),
            };
            if excluded & start.live == 0 {
                let safe = glyphs.live;
                let found =
                    self.walk_marks(start.glyph, glyphs, marks, gsub.as_ref(), gpos.as_ref());
                let mut report = WalkReport {
                    mapped,
                    safe,
                    marks: found.live & !safe,
                    glyphs: [0; CODES_LEN],
                    fail_closed: None,
                    passes,
                };
                for (index, glyph) in found.iter() {
                    report.glyphs[index] = u16::try_from(glyph.to_u32()).unwrap_or(0);
                }
                return report;
            }
            start.live &= !excluded;
        }
    }

    /// The alphabet's safe characters `safe` (their glyphs after GSUB),
    /// with each of `marks` whose one pass beside them and the marks taken
    /// before it excludes nothing, from the cmap glyphs `nominal`. A pass
    /// that cannot read a table takes no mark: the alphabet keeps what it
    /// proved. No mark is walked beside an empty alphabet.
    fn walk_marks(
        &self,
        nominal: [GlyphId; CODES_LEN],
        safe: Glyphs,
        marks: u32,
        gsub: Option<&Reached>,
        gpos: Option<&Reached>,
    ) -> Glyphs {
        let mut found = safe;
        if safe.live == 0 {
            return found;
        }
        for index in ALPHABET_LEN..CODES_LEN {
            if marks & (1 << index) == 0 {
                continue;
            }
            let trial = Glyphs {
                live: found.live | 1 << index,
                glyph: nominal,
            };
            if let Ok((excluded, glyphs)) = self.pass(trial, gsub, gpos)
                && excluded & trial.live == 0
            {
                found = Glyphs {
                    live: trial.live,
                    glyph: glyphs.glyph,
                };
            }
        }
        found
    }

    /// One pass over the live characters of `start`: the characters any
    /// rule excludes, and each one's glyph after GSUB.
    fn pass(
        &self,
        start: Glyphs,
        gsub: Option<&Reached>,
        gpos: Option<&Reached>,
    ) -> Result<(u32, Glyphs), FailClosed> {
        let mut glyphs = start;
        let mut excluded = self.excluded_by_class(&glyphs);
        if let (Some(reached), Ok(table)) = (gsub, self.font.gsub()) {
            let lookups = table.lookup_list().map_err(|_| FailClosed::Unreadable)?;
            for stage in &reached.stages {
                for &index in stage {
                    let lookup = lookups
                        .lookups()
                        .get(usize::from(index))
                        .map_err(|_| FailClosed::Unreadable)?;
                    excluded |= self.skipped(
                        &glyphs,
                        lookup.lookup_flag().to_bits(),
                        lookup.mark_filtering_set(),
                    );
                    let random = reached.random.contains(&index);
                    excluded |= self
                        .substitute(&lookup, &mut glyphs, random)
                        .map_err(|_| FailClosed::Unreadable)?;
                    excluded |= self.excluded_by_class(&glyphs);
                }
            }
        }
        if let (Some(reached), Ok(table)) = (gpos, self.font.gpos()) {
            let lookups = table.lookup_list().map_err(|_| FailClosed::Unreadable)?;
            for stage in &reached.stages {
                for &index in stage {
                    let lookup = lookups
                        .lookups()
                        .get(usize::from(index))
                        .map_err(|_| FailClosed::Unreadable)?;
                    excluded |= self.skipped(
                        &glyphs,
                        lookup.lookup_flag().to_bits(),
                        lookup.mark_filtering_set(),
                    );
                    excluded |= self
                        .position(&lookup, &glyphs)
                        .map_err(|_| FailClosed::Unreadable)?;
                }
            }
        }
        self.aat_kerning(&glyphs)?;
        Ok((excluded, glyphs))
    }

    fn props(&self, glyph: GlyphId) -> Props {
        match &self.classes {
            None => Props::Base,
            Some(classes) => match classes.get(glyph) {
                1 => Props::Base,
                2 => Props::Ligature,
                3 => Props::Mark,
                4 => Props::Component,
                _ => Props::Unclassified,
            },
        }
    }

    /// Characters whose glyph is classed as a mark or a ligature.
    fn excluded_by_class(&self, glyphs: &Glyphs) -> u32 {
        glyphs.matching(|glyph| matches!(self.props(glyph), Props::Ligature | Props::Mark))
    }

    /// Characters a lookup with `flag` (and `filter`, its mark filtering
    /// set) would skip, as harfbuzz's `check_glyph_property` decides: base
    /// glyphs, ligatures or marks it ignores, and marks outside its
    /// filtering set or attachment class. Components and unclassified
    /// glyphs are never skipped.
    fn skipped(&self, glyphs: &Glyphs, flag: u16, filter: Option<u16>) -> u32 {
        const IGNORE_BASE_GLYPHS: u16 = 0x0002;
        const IGNORE_LIGATURES: u16 = 0x0004;
        const IGNORE_MARKS: u16 = 0x0008;
        const USE_MARK_FILTERING_SET: u16 = 0x0010;
        const MARK_ATTACHMENT_TYPE: u16 = 0xFF00;
        glyphs.matching(|glyph| match self.props(glyph) {
            Props::Base => flag & IGNORE_BASE_GLYPHS != 0,
            Props::Ligature => flag & IGNORE_LIGATURES != 0,
            Props::Mark => {
                if flag & IGNORE_MARKS != 0 {
                    true
                } else if flag & USE_MARK_FILTERING_SET != 0 {
                    !self.in_mark_set(filter, glyph)
                } else {
                    let wanted = flag & MARK_ATTACHMENT_TYPE;
                    wanted != 0 && self.attach_class(glyph) << 8 != wanted
                }
            }
            Props::Component | Props::Unclassified => false,
        })
    }

    /// Whether `glyph` is in GDEF's mark glyph set `filter`; an unreadable
    /// or missing set holds nothing.
    fn in_mark_set(&self, filter: Option<u16>, glyph: GlyphId) -> bool {
        let Some(sets) = self
            .gdef
            .as_ref()
            .and_then(Gdef::mark_glyph_sets_def)
            .and_then(Result::ok)
        else {
            return false;
        };
        filter
            .and_then(|index| sets.coverages().get(usize::from(index)).ok())
            .is_some_and(|coverage| coverage.get(glyph).is_some())
    }

    /// `glyph`'s GDEF mark attachment class (0 when GDEF has none).
    fn attach_class(&self, glyph: GlyphId) -> u16 {
        self.gdef
            .as_ref()
            .and_then(Gdef::mark_attach_class_def)
            .and_then(Result::ok)
            .map_or(0, |classes| classes.get(glyph))
    }

    /// The lookups GSUB and GPOS reach under the features. A table that
    /// is present but unreadable is an error: the face fails closed.
    fn reached(&self) -> Result<(Option<Reached>, Option<Reached>), ReadError> {
        let gsub = match optional(self.font.gsub())? {
            Some(table) => reached_lookups(
                &table.script_list()?,
                &table.feature_list()?,
                table.feature_variations().transpose()?,
                table.lookup_list()?.lookup_count(),
                self.coords,
                self.features,
                true,
            )?,
            None => None,
        };
        let gpos = match optional(self.font.gpos())? {
            Some(table) => reached_lookups(
                &table.script_list()?,
                &table.feature_list()?,
                table.feature_variations().transpose()?,
                table.lookup_list()?.lookup_count(),
                self.coords,
                self.features,
                false,
            )?,
            None => None,
        };
        Ok((gsub, gpos))
    }

    fn substitute(
        &self,
        lookup: &SubstitutionLookup,
        glyphs: &mut Glyphs,
        random: bool,
    ) -> Excluded {
        let mut excluded = 0;
        match lookup.subtables()? {
            SubstitutionSubtables::Single(subtables) => {
                // A glyph takes the first subtable that covers it.
                let mut done = 0u32;
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    for index in 0..CODES_LEN {
                        if glyphs.live & (1 << index) == 0 || done & (1 << index) != 0 {
                            continue;
                        }
                        if let Some(new) = single(&subtable, glyphs.glyph[index])? {
                            glyphs.glyph[index] = new;
                            done |= 1 << index;
                        }
                    }
                }
            }
            SubstitutionSubtables::Alternate(subtables) => {
                let mut done = 0u32;
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    let coverage = subtable.coverage()?;
                    for index in 0..CODES_LEN {
                        if glyphs.live & (1 << index) == 0 || done & (1 << index) != 0 {
                            continue;
                        }
                        let Some(at) = coverage.get(glyphs.glyph[index]) else {
                            continue;
                        };
                        done |= 1 << index;
                        if random {
                            excluded |= 1 << index;
                            continue;
                        }
                        let set = subtable.alternate_sets().get(usize::from(at))?;
                        match set.alternate_glyph_ids().first() {
                            Some(first) => glyphs.glyph[index] = GlyphId::from(first.get()),
                            None => excluded |= 1 << index,
                        }
                    }
                }
            }
            SubstitutionSubtables::Multiple(subtables) => {
                for subtable in subtables.iter() {
                    excluded |= glyphs.covered(&subtable?.coverage()?);
                }
            }
            SubstitutionSubtables::Ligature(subtables) => {
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    let coverage = subtable.coverage()?;
                    let sets = subtable.ligature_sets();
                    for (index, glyph) in glyphs.iter() {
                        let Some(at) = coverage.get(glyph) else {
                            continue;
                        };
                        for ligature in sets.get(usize::from(at))?.ligatures().iter() {
                            let ligature = ligature?;
                            let parts: Vec<u32> = ligature
                                .component_glyph_ids()
                                .iter()
                                .map(|part| glyphs.is(part.get()))
                                .collect();
                            if parts.iter().all(|bits| *bits != 0) {
                                excluded |= (1 << index) | parts.iter().fold(0, |a, b| a | b);
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Contextual(subtables) => {
                for subtable in subtables.iter() {
                    excluded |= sequence(&subtable?, glyphs)?;
                }
            }
            SubstitutionSubtables::ChainContextual(subtables) => {
                for subtable in subtables.iter() {
                    excluded |= chained(&subtable?, glyphs)?;
                }
            }
            SubstitutionSubtables::Reverse(subtables) => {
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    let input = glyphs.covered(&subtable.coverage()?);
                    let mut context = input != 0;
                    for coverage in subtable
                        .backtrack_coverages()
                        .iter()
                        .chain(subtable.lookahead_coverages().iter())
                    {
                        context &= glyphs.covered(&coverage?) != 0;
                    }
                    if context {
                        excluded |= input;
                    }
                }
            }
        }
        Ok(excluded)
    }

    fn position(&self, lookup: &PositionLookup, glyphs: &Glyphs) -> Excluded {
        let mut excluded = 0;
        match lookup.subtables()? {
            // Context-free: the single shape holds it.
            PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(subtables) => {
                for subtable in subtables.iter() {
                    excluded |= pairs(&subtable?, glyphs)?;
                }
            }
            PositionSubtables::Cursive(subtables) => {
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    let coverage = subtable.coverage()?;
                    let records = subtable.entry_exit_record();
                    let data = subtable.offset_data();
                    let (mut entries, mut exits) = (0u32, 0u32);
                    for (index, glyph) in glyphs.iter() {
                        let Some(at) = coverage.get(glyph) else {
                            continue;
                        };
                        let Some(record) = records.get(usize::from(at)) else {
                            continue;
                        };
                        if anchor(record.entry_anchor(data)) {
                            entries |= 1 << index;
                        }
                        if anchor(record.exit_anchor(data)) {
                            exits |= 1 << index;
                        }
                    }
                    if entries != 0 && exits != 0 {
                        excluded |= entries | exits;
                    }
                }
            }
            PositionSubtables::MarkToBase(subtables) => {
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    if glyphs.covered(&subtable.base_coverage()?) != 0 {
                        excluded |= glyphs.covered(&subtable.mark_coverage()?);
                    }
                }
            }
            PositionSubtables::MarkToLig(subtables) => {
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    if glyphs.covered(&subtable.ligature_coverage()?) != 0 {
                        excluded |= glyphs.covered(&subtable.mark_coverage()?);
                    }
                }
            }
            PositionSubtables::MarkToMark(subtables) => {
                for subtable in subtables.iter() {
                    let subtable = subtable?;
                    if glyphs.covered(&subtable.mark2_coverage()?) != 0 {
                        excluded |= glyphs.covered(&subtable.mark1_coverage()?);
                    }
                }
            }
            PositionSubtables::Contextual(subtables) => {
                for subtable in subtables.iter() {
                    excluded |= sequence(&subtable?, glyphs)?;
                }
            }
            PositionSubtables::ChainContextual(subtables) => {
                for subtable in subtables.iter() {
                    excluded |= chained(&subtable?, glyphs)?;
                }
            }
        }
        Ok(excluded)
    }

    /// `kerx` and legacy `kern`: the formats that read the kern mask are
    /// inert with `kern` off; a state machine that classes a live glyph
    /// fails the face closed.
    fn aat_kerning(&self, glyphs: &Glyphs) -> Result<(), FailClosed> {
        use read_fonts::tables::aat::class::OUT_OF_BOUNDS;
        use read_fonts::tables::{kern, kerx};
        let classes_a_glyph = |class: &dyn Fn(GlyphId16) -> Option<u16>| {
            glyphs.iter().any(|(_, glyph)| {
                u16::try_from(glyph.to_u32())
                    .ok()
                    .and_then(|glyph| class(GlyphId16::new(glyph)))
                    .is_some_and(|class| class != u16::from(OUT_OF_BOUNDS))
            })
        };
        let unreadable = |_| FailClosed::Unreadable;
        if let Some(table) = optional(self.font.kerx()).map_err(unreadable)? {
            for subtable in table.subtables().iter() {
                let subtable = subtable.map_err(unreadable)?;
                let machine = match subtable.kind() {
                    Ok(kerx::SubtableKind::Format1(format)) => {
                        classes_a_glyph(&|glyph| format.state_table.class(glyph.into()).ok())
                    }
                    Ok(kerx::SubtableKind::Format4(format)) => {
                        classes_a_glyph(&|glyph| format.state_table.class(glyph.into()).ok())
                    }
                    Ok(_) => self.features.kerning(),
                    Err(_) => true,
                };
                if machine {
                    return Err(FailClosed::KerningStateMachine);
                }
            }
        }
        if let Some(table) = optional(self.font.kern()).map_err(unreadable)? {
            for subtable in table.subtables() {
                let subtable = subtable.map_err(unreadable)?;
                let machine = match subtable.kind() {
                    Ok(kern::SubtableKind::Format1(format)) => {
                        classes_a_glyph(&|glyph| format.class(glyph).ok().map(u16::from))
                    }
                    Ok(_) => self.features.kerning(),
                    Err(_) => true,
                };
                if machine {
                    return Err(FailClosed::KerningStateMachine);
                }
            }
        }
        Ok(())
    }
}

/// An absent table is `None`; a present one that does not parse is an
/// error.
fn optional<T>(table: Result<T, ReadError>) -> Result<Option<T>, ReadError> {
    match table {
        Ok(table) => Ok(Some(table)),
        Err(ReadError::TableIsMissing(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A single substitution's output for `glyph`, if it covers it.
fn single(subtable: &SingleSubst, glyph: GlyphId) -> Result<Option<GlyphId>, ReadError> {
    Ok(match subtable {
        SingleSubst::Format1(format) => format.coverage()?.get(glyph).map(|_| {
            let delta = i32::from(format.delta_glyph_id());
            // harfbuzz wraps the sum to 16 bits.
            let sum = (i64::from(glyph.to_u32()) + i64::from(delta)).rem_euclid(1 << 16);
            GlyphId::new(sum as u32)
        }),
        SingleSubst::Format2(format) => match format.coverage()?.get(glyph) {
            Some(at) => Some(GlyphId::from(
                format
                    .substitute_glyph_ids()
                    .get(usize::from(at))
                    .ok_or(ReadError::OutOfBounds)?
                    .get(),
            )),
            None => None,
        },
    })
}

/// Whether an optional anchor offset names an anchor.
fn anchor(anchor: Option<Result<AnchorTable, ReadError>>) -> bool {
    anchor.is_some()
}

/// Whether a value record changes nothing: no adjustment, no device.
fn null_value(value: &ValueRecord) -> bool {
    let zero = |field: Option<i16>| field.unwrap_or(0) == 0;
    zero(value.x_placement())
        && zero(value.y_placement())
        && zero(value.x_advance())
        && zero(value.y_advance())
        && value.x_placement_device.get().is_null()
        && value.y_placement_device.get().is_null()
        && value.x_advance_device.get().is_null()
        && value.y_advance_device.get().is_null()
}

/// Pair adjustment: both characters of every pair of live glyphs whose
/// values are not null.
fn pairs(subtable: &PairPos, glyphs: &Glyphs) -> Excluded {
    let mut excluded = 0;
    match subtable {
        PairPos::Format1(format) => {
            let coverage = format.coverage()?;
            let sets = format.pair_sets();
            for (first, glyph) in glyphs.iter() {
                let Some(at) = coverage.get(glyph) else {
                    continue;
                };
                for record in sets.get(usize::from(at))?.pair_value_records().iter() {
                    let record = record?;
                    let second = glyphs.is(record.second_glyph());
                    if second != 0
                        && !(null_value(record.value_record1())
                            && null_value(record.value_record2()))
                    {
                        excluded |= (1 << first) | second;
                    }
                }
            }
        }
        PairPos::Format2(format) => {
            let coverage = format.coverage()?;
            let first_classes = format.class_def1()?;
            let second_classes = format.class_def2()?;
            let rows = format.class1_records();
            for (first, glyph) in glyphs.iter() {
                if coverage.get(glyph).is_none() {
                    continue;
                }
                let row = rows.get(usize::from(first_classes.get(glyph)))?;
                for (second, other) in glyphs.iter() {
                    let class = usize::from(second_classes.get(other));
                    let cell = row.class2_records().get(class)?;
                    if !(null_value(cell.value_record1()) && null_value(cell.value_record2())) {
                        excluded |= (1 << first) | (1 << second);
                    }
                }
            }
        }
    }
    Ok(excluded)
}

/// One position of a rule: the live characters whose glyph meets it.
fn meets_all(positions: &[u32]) -> bool {
    positions.iter().all(|bits| *bits != 0)
}

/// Contextual rules (GSUB 5, GPOS 7): the characters at the input
/// positions of every rule that can match a sequence of live glyphs.
fn sequence(subtable: &SequenceContext, glyphs: &Glyphs) -> Excluded {
    let mut excluded = 0;
    match subtable {
        SequenceContext::Format1(format) => {
            let coverage = format.coverage()?;
            for (first, glyph) in glyphs.iter() {
                let Some(at) = coverage.get(glyph) else {
                    continue;
                };
                let Some(set) = format.seq_rule_sets().get(usize::from(at)).transpose()? else {
                    continue;
                };
                for rule in set.seq_rules().iter() {
                    let input: Vec<u32> = rule?
                        .input_sequence()
                        .iter()
                        .map(|part| glyphs.is(part.get()))
                        .collect();
                    if meets_all(&input) {
                        excluded |= input.iter().fold(1 << first, |a, b| a | b);
                    }
                }
            }
        }
        SequenceContext::Format2(format) => {
            let coverage = format.coverage()?;
            let classes = format.class_def()?;
            for (first, glyph) in glyphs.iter() {
                if coverage.get(glyph).is_none() {
                    continue;
                }
                let class = classes.get(glyph);
                let Some(set) = format
                    .class_seq_rule_sets()
                    .get(usize::from(class))
                    .transpose()?
                else {
                    continue;
                };
                for rule in set.class_seq_rules().iter() {
                    let input: Vec<u32> = rule?
                        .input_sequence()
                        .iter()
                        .map(|class| glyphs.in_class(&classes, class.get()))
                        .collect();
                    if meets_all(&input) {
                        excluded |= input.iter().fold(1 << first, |a, b| a | b);
                    }
                }
            }
        }
        SequenceContext::Format3(format) => {
            let mut input = Vec::new();
            for coverage in format.coverages().iter() {
                input.push(glyphs.covered(&coverage?));
            }
            if meets_all(&input) {
                excluded |= input.iter().fold(0, |a, b| a | b);
            }
        }
    }
    Ok(excluded)
}

/// Chained contextual rules (GSUB 6, GPOS 8): as [`sequence`], with every
/// backtrack and lookahead position met too.
fn chained(subtable: &ChainedSequenceContext, glyphs: &Glyphs) -> Excluded {
    let mut excluded = 0;
    match subtable {
        ChainedSequenceContext::Format1(format) => {
            let coverage = format.coverage()?;
            for (first, glyph) in glyphs.iter() {
                let Some(at) = coverage.get(glyph) else {
                    continue;
                };
                let Some(set) = format
                    .chained_seq_rule_sets()
                    .get(usize::from(at))
                    .transpose()?
                else {
                    continue;
                };
                for rule in set.chained_seq_rules().iter() {
                    let rule = rule?;
                    let parts = |sequence: &[read_fonts::types::BigEndian<GlyphId16>]| {
                        sequence
                            .iter()
                            .map(|part| glyphs.is(part.get()))
                            .collect::<Vec<u32>>()
                    };
                    let input = parts(rule.input_sequence());
                    if meets_all(&input)
                        && meets_all(&parts(rule.backtrack_sequence()))
                        && meets_all(&parts(rule.lookahead_sequence()))
                    {
                        excluded |= input.iter().fold(1 << first, |a, b| a | b);
                    }
                }
            }
        }
        ChainedSequenceContext::Format2(format) => {
            let coverage = format.coverage()?;
            let backtrack = format.backtrack_class_def()?;
            let input_classes = format.input_class_def()?;
            let lookahead = format.lookahead_class_def()?;
            for (first, glyph) in glyphs.iter() {
                if coverage.get(glyph).is_none() {
                    continue;
                }
                let class = input_classes.get(glyph);
                let Some(set) = format
                    .chained_class_seq_rule_sets()
                    .get(usize::from(class))
                    .transpose()?
                else {
                    continue;
                };
                for rule in set.chained_class_seq_rules().iter() {
                    let rule = rule?;
                    let parts =
                        |classes: &ClassDef, sequence: &[read_fonts::types::BigEndian<u16>]| {
                            sequence
                                .iter()
                                .map(|class| glyphs.in_class(classes, class.get()))
                                .collect::<Vec<u32>>()
                        };
                    let input = parts(&input_classes, rule.input_sequence());
                    if meets_all(&input)
                        && meets_all(&parts(&backtrack, rule.backtrack_sequence()))
                        && meets_all(&parts(&lookahead, rule.lookahead_sequence()))
                    {
                        excluded |= input.iter().fold(1 << first, |a, b| a | b);
                    }
                }
            }
        }
        ChainedSequenceContext::Format3(format) => {
            let mut input = Vec::new();
            for coverage in format.input_coverages().iter() {
                input.push(glyphs.covered(&coverage?));
            }
            let mut context = Vec::new();
            for coverage in format
                .backtrack_coverages()
                .iter()
                .chain(format.lookahead_coverages().iter())
            {
                context.push(glyphs.covered(&coverage?));
            }
            if meets_all(&input) && meets_all(&context) {
                excluded |= input.iter().fold(0, |a, b| a | b);
            }
        }
    }
    Ok(excluded)
}

/// The lookups one table reaches under `features`, staged as harfrust
/// stages them, or `None` when the table selects no script or language
/// system.
fn reached_lookups(
    scripts: &ScriptList,
    list: &FeatureList,
    variations: Option<FeatureVariations>,
    lookup_count: u16,
    coords: &[F2Dot14],
    features: &WalkFeatures,
    gsub: bool,
) -> Result<Option<Reached>, ReadError> {
    let Some(selected) = scripts.select(&[UNKNOWN_SCRIPT]) else {
        return Ok(None);
    };
    let script = scripts.get(selected.index)?.element;
    let langsys: Option<LangSys> = match script.lang_sys_index_for_tag(DEFAULT_LANGUAGE) {
        Some(index) => Some(script.lang_sys(index)?.element),
        None => script.default_lang_sys().transpose()?,
    };
    let Some(langsys) = langsys else {
        return Ok(None);
    };
    // harfrust evaluates feature variations only off the default instance.
    let variation = if coords.iter().all(|coord| *coord == F2Dot14::ZERO) {
        None
    } else {
        variations
            .as_ref()
            .and_then(|variations| variation_index(variations, coords))
    };
    let feature = |index: u16| -> Result<Feature, ReadError> {
        if let (Some(variations), Some(variation)) = (&variations, variation)
            && let Some(substituted) = substitution(variations, variation, index)
        {
            return Ok(substituted);
        }
        Ok(list.get(index)?.element)
    };
    let mut first = Vec::new();
    let mut rest = Vec::new();
    let mut random = Vec::new();
    let required = langsys.required_feature_index();
    if required != 0xFFFF {
        let tag = list.get(required)?.tag;
        let stage = if gsub && tag != FIRST_STAGE && features.mapped(tag) {
            &mut rest
        } else {
            &mut first
        };
        stage.extend(
            feature(required)?
                .lookup_list_indices()
                .iter()
                .map(|i| i.get())
                .filter(|i| *i < lookup_count),
        );
    }
    for tag in &features.on {
        let Some(index) = langsys.feature_index_for_tag(list, *tag) else {
            continue;
        };
        let lookups = feature(index)?;
        let lookups = lookups.lookup_list_indices();
        let stage = if gsub && *tag == FIRST_STAGE {
            &mut first
        } else {
            &mut rest
        };
        stage.extend(
            lookups
                .iter()
                .map(|i| i.get())
                .filter(|i| *i < lookup_count),
        );
        if *tag == RAND {
            random.extend(
                lookups
                    .iter()
                    .map(|i| i.get())
                    .filter(|i| *i < lookup_count),
            );
        }
    }
    let mut stages = Vec::new();
    for mut stage in [first, rest] {
        stage.sort_unstable();
        stage.dedup();
        stages.push(stage);
    }
    if !gsub {
        let mut all: Vec<u16> = stages.concat();
        all.sort_unstable();
        all.dedup();
        stages = vec![all];
    }
    Ok(Some(Reached { stages, random }))
}

/// The first feature-variation record whose conditions all hold at
/// `coords`, as harfrust picks it (`feature_variation_index`): a record
/// with no condition set always holds, and one whose set does not read
/// never does; a condition that does not read is skipped, and one other
/// than an axis range never holds.
fn variation_index(variations: &FeatureVariations, coords: &[F2Dot14]) -> Option<u32> {
    let data = variations.offset_data();
    for (index, record) in variations.feature_variation_records().iter().enumerate() {
        if record.condition_set_offset().is_null() {
            return Some(index as u32);
        }
        let Some(Ok(set)) = record.condition_set(data) else {
            continue;
        };
        let holds =
            set.conditions()
                .iter()
                .filter_map(Result::ok)
                .all(|condition| match condition {
                    Condition::Format1AxisRange(range) => {
                        let coord = coords
                            .get(usize::from(range.axis_index()))
                            .copied()
                            .unwrap_or_default();
                        coord >= range.filter_range_min_value()
                            && coord <= range.filter_range_max_value()
                    }
                    _ => false,
                });
        if holds {
            return Some(index as u32);
        }
    }
    None
}

/// The feature `index` is replaced by under variation record `variation`.
fn substitution<'a>(
    variations: &FeatureVariations<'a>,
    variation: u32,
    index: u16,
) -> Option<Feature<'a>> {
    let record = variations
        .feature_variation_records()
        .get(variation as usize)?;
    let table = record
        .feature_table_substitution(variations.offset_data())?
        .ok()?;
    let records = table.substitutions();
    let at = records
        .binary_search_by_key(&index, |record| record.feature_index())
        .ok()?;
    records.get(at)?.alternate_feature(table.offset_data()).ok()
}
