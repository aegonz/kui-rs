//! The figure verbs ([`MeasureCx::figure_size`], [`PaintCx::figure`]): a
//! [`Figure`] laid out and drawn in three parts on one row.
//!
//! A figure is a body of codes between a prefix and a suffix (kui-locale's
//! [`Fmt::figure`](kui_locale::Fmt::figure)). Its body is drawn from its
//! numeric style's table ([`NumericFace`]) with no shape, and an affix
//! written in marks alone ([`Figure::joins`]: a sign, a percent sign and
//! the space before it, parentheses) joins the body as codes. An affix that
//! does not join (a currency symbol, a letter) is drawn apart, from the
//! window's affix cache ([`Affixes`]): its glyphs, shaped once for its
//! style, scale and text. A mark the face has not proved yet is proved on
//! its first figure (kui-text's numeric module, stage 2): until it lands,
//! and wherever the table cannot draw the body (no table yet, a style it
//! does not serve, digits that are not Latin, a code it refuses), the body
//! is shaped with its joined affixes, through the node's shape path, and
//! the affixes apart still come from the cache.
//!
//! **One geometry.** Whatever draws the body, the prefix apart starts at
//! 0, the body at the prefix's width, and the suffix apart at the prefix's
//! and the body's: whole device pixels each, so no part kerns against
//! another. The table and the shaper place a body alike (on the digit
//! pitch at 1x, kui-text's shaper too), so a figure does not move when its
//! table or a mark lands. A mark the face refuses sends the affix that
//! holds it apart (one move, on the landing frame, which measures again)
//! and a body that holds it to the shaper.
//!
//! **Right-to-left figures.** A figure whose affix apart holds
//! right-to-left text ([`Figure::has_rtl_affix`]: ar_EG's sign `ALM -`, its
//! percent sign, the RLM before its money, an Arabic currency or day
//! period), or whose digits are right-to-left (N'Ko's), is not three parts
//! from the left: the bidi algorithm orders it (UAX #9), so ar_EG's minus
//! lands right of the digits and its percent sign, currency and day period
//! left of them. The shaper draws such a figure whole, as one text, as
//! [`PaintCx::text`] would draw it written out, and its decimal mark is
//! where that text's caret stops put it. It takes no table, so a landing
//! moves nothing either.

use kui_locale::{Figure, codes};
use kui_records::{AA_PAD_PX, GlyphRec, Paint, RowIndex, Run, SNAP_PAD_PX, SlotRef, flags};
use kui_text::{
    DecorationGeometry, GlyphKey, GlyphPlace, MarkStatus, NUMERIC_MARKS, ShapedText, StyleId,
    TextDecoration, TextEngine,
};
use kui_types::Align2;

use super::cx::{anchor_origin_px, decoration_record};
use super::text::{self, HandlePolicy, NumericStyle, PlacedNumeric, WindowText};
use super::{MeasureCx, PaintCx, Phases};
use crate::node::NodeId;
use crate::numeric::MAX_NUM_BYTES;
use crate::paint::Scratch;

/// The most affixes a window keeps ([`Affixes`]).
pub(crate) const AFFIXES: usize = 64;
/// The most glyphs its affixes hold together.
pub(crate) const AFFIX_GLYPHS: usize = 384;
/// The most underline cuts its affixes hold together.
pub(crate) const AFFIX_CUTS: usize = 128;
/// The most glyphs one affix keeps: an affix is at most
/// [`kui_locale::AFFIX_MAX`] bytes, a glyph a character at most.
const AFFIX_EACH: usize = 32;

// The affixes' lists at their bounds; a shaped body's caret stops
// (`Affixes::stops`, `bytes`) are on top, about a kilobyte at most.
const _: () = assert!(
    AFFIXES * size_of::<Affix>()
        + AFFIX_GLYPHS * size_of::<(GlyphKey, [i32; 2])>()
        + AFFIX_CUTS * size_of::<[f32; 2]>()
        <= 16 * 1024,
    "a window's affixes take 16 KB at most"
);
const _: () = assert!(
    AFFIXES >= 2 && 2 * AFFIX_EACH <= AFFIX_GLYPHS && 2 * AFFIX_EACH <= AFFIX_CUTS,
    "a figure's two affixes fit in a cleared list (`Affixes::pair`)"
);
const _: () = assert!(kui_locale::AFFIX_MAX <= 24, "an affix's key holds 24 bytes");
// `Parts::join` would otherwise stop a longer body short in a release
// build, and the figure would be written with digits missing.
const _: () = assert!(
    kui_locale::BODY_MAX <= MAX_NUM_BYTES,
    "a figure's body fits a placed line"
);

/// The UTF-8 the shaper draws for a figure at most: a body of
/// [`MAX_NUM_BYTES`] codes, three bytes each, or a whole figure as the
/// locale writes it ([`kui_locale::UTF8_MAX`], [`Route::Whole`]).
const WRITTEN_MAX: usize = kui_locale::UTF8_MAX;
const _: () = assert!(
    3 * MAX_NUM_BYTES <= WRITTEN_MAX,
    "a body's codes fit the written text"
);
/// The glyphs a figure draws at most: a body's, and two affixes'.
const FIGURE_GLYPHS: usize = MAX_NUM_BYTES + 2 * AFFIX_EACH;
/// The underline cuts a figure takes at most: a body's, and two affixes'.
const FIGURE_CUTS: usize = MAX_NUM_BYTES + 2 * AFFIX_EACH;

/// A figure's size as [`MeasureCx::figure_size`] reports it, in logical
/// units on the device grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FigureSize {
    /// Its width: the prefix's, the body's and the suffix's, whole device
    /// pixels each, over the scale; for a figure shaped whole (the bidi
    /// algorithm orders it: [`MeasureCx::figure_size`]), its text's.
    pub width: f32,
    /// Its height: its numeric style's line.
    pub height: f32,
    /// Its baseline from its top, on the device pixel its glyphs are
    /// drawn on.
    pub baseline: f32,
    /// Where its decimal mark starts from its left, or its body's right
    /// edge when it has none: the x that decimal alignment lines up.
    pub decimal_x: f32,
}

impl FigureSize {
    /// The size of a figure that draws nothing (no text engine, an unknown
    /// style).
    pub const NONE: Self = Self {
        width: 0.0,
        height: 0.0,
        baseline: 0.0,
        decimal_x: 0.0,
    };
}

/// An affix's key: its bytes as three words, its style and its scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AffixKey {
    text: [u64; 3],
    scale: u32,
    style: StyleId,
    len: u8,
}

impl AffixKey {
    fn new(text: &[u8], style: StyleId, scale: f32) -> Self {
        let mut bytes = [0_u8; 24];
        let len = text.len().min(bytes.len());
        bytes[..len].copy_from_slice(&text[..len]);
        let word = |at: usize| {
            let mut word = [0; 8];
            word.copy_from_slice(&bytes[at..at + 8]);
            u64::from_le_bytes(word)
        };
        Self {
            text: [word(0), word(8), word(16)],
            scale: scale.to_bits(),
            style,
            len: len as u8,
        }
    }
}

/// An affix drawn apart from its figure's body ([`Affixes`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct Affix {
    key: AffixKey,
    /// Its glyphs' range in [`Affixes::glyphs`].
    glyphs: [u16; 2],
    /// Its underline cuts' range in [`Affixes::cuts`].
    cuts: [u16; 2],
    /// Its width, whole device pixels: where the part after it starts.
    width: i32,
    /// The right edge its furthest glyph reaches, device pixels: where a
    /// line across the figure ends when it ends the figure.
    right: f32,
    /// Its ink box from its left and its baseline's row, device pixels;
    /// `None` when no glyph of it draws a pixel.
    ink: Option<[i32; 4]>,
    /// Whether a glyph of it comes from a colour face.
    color: bool,
}

/// The window's affixes drawn apart: per style, scale and text, the
/// glyphs of its shape (each key, its x from the affix's left and its y
/// from its baseline's row), its width and ink box, and for an underlined
/// style where its ink cuts the underline. A lookup tries the last entry
/// found, then each, comparing a few words: no hash, no allocation. A miss
/// shapes the affix ([`TextEngine::shape`]), once. Held to [`AFFIXES`]
/// entries, [`AFFIX_GLYPHS`] glyphs and [`AFFIX_CUTS`] cuts (16 KB): one
/// more clears them all, as does a new font library
/// ([`Phases::relayout_all`]).
#[derive(Default)]
pub(crate) struct Affixes {
    entries: Vec<Affix>,
    glyphs: Vec<(GlyphKey, [i32; 2])>,
    cuts: Vec<[f32; 2]>,
    /// The entry found last for each part (prefix, suffix): a column's
    /// figures share their affixes.
    last: [usize; 2],
    /// Raised by each [`Self::clear`]: an [`Affix`] found before a clear
    /// holds ranges the clear dropped ([`Self::pair`]).
    epoch: u32,
    /// A shaped body's caret stops and their bytes: where its decimal mark
    /// starts (the shaped path's, cold).
    stops: Vec<f32>,
    bytes: Vec<u32>,
    /// Lookups, and the misses among them.
    #[cfg(any(test, feature = "counters"))]
    pub(crate) lookups: u64,
    #[cfg(any(test, feature = "counters"))]
    pub(crate) misses: u64,
}

impl Affixes {
    /// Forget every affix.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.glyphs.clear();
        self.cuts.clear();
        self.last = [0; 2];
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// A figure's prefix and suffix drawn apart (`None` for an empty or
    /// joined one: `texts`), in `style` at `scale`; a miss shapes it, once.
    /// A paint recheck shapes on a miss too, as the engine's shape cache
    /// does for its body: an affix the list lost since the node painted is
    /// drawn again, as the paint drew it, so the recheck agrees. A suffix's
    /// miss that clears the list drops the prefix found before it, so the
    /// prefix is found again: both then hold ranges in the list as it
    /// stands (two affixes always fit in a cleared list).
    #[inline]
    fn pair(
        &mut self,
        engine: &mut TextEngine,
        texts: [Option<&[u8]>; 2],
        style: StyleId,
        scale: f32,
    ) -> [Option<Affix>; 2] {
        let mut get = |affixes: &mut Self, part: usize| {
            let text = texts[part]?;
            affixes.get(engine, part, text, style, scale)
        };
        let mut prefix = get(self, 0);
        let epoch = self.epoch;
        let suffix = get(self, 1);
        if self.epoch != epoch && prefix.is_some() {
            prefix = get(self, 0);
            debug_assert!(
                self.epoch == epoch.wrapping_add(1),
                "two affixes fit in a cleared list"
            );
        }
        [prefix, suffix]
    }

    /// How many affixes are kept.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// `text`'s affix (UTF-8) in `style` at `scale`, as `part` of a figure
    /// (0 the prefix, 1 the suffix), shaped on a miss; `None` for a style
    /// past the engine's table.
    #[inline]
    fn get(
        &mut self,
        engine: &mut TextEngine,
        part: usize,
        text: &[u8],
        style: StyleId,
        scale: f32,
    ) -> Option<Affix> {
        let key = AffixKey::new(text, style, scale);
        #[cfg(any(test, feature = "counters"))]
        {
            self.lookups += 1;
        }
        if let Some(hit) = self.entries.get(self.last[part])
            && hit.key == key
        {
            return Some(*hit);
        }
        if let Some(at) = self.entries.iter().position(|entry| entry.key == key) {
            self.last[part] = at;
            return Some(self.entries[at]);
        }
        self.miss(engine, part, key, text, style, scale)
    }

    fn glyphs_of(&self, affix: &Affix) -> &[(GlyphKey, [i32; 2])] {
        &self.glyphs[usize::from(affix.glyphs[0])..usize::from(affix.glyphs[1])]
    }

    fn cuts_of(&self, affix: &Affix) -> &[[f32; 2]] {
        &self.cuts[usize::from(affix.cuts[0])..usize::from(affix.cuts[1])]
    }

    #[cold]
    #[inline(never)]
    fn miss(
        &mut self,
        engine: &mut TextEngine,
        part: usize,
        key: AffixKey,
        text: &[u8],
        style: StyleId,
        scale: f32,
    ) -> Option<Affix> {
        #[cfg(any(test, feature = "counters"))]
        {
            self.misses += 1;
        }
        let text = std::str::from_utf8(text).ok()?;
        let underline = engine.text_style(style)?.decoration.underline;
        // The underline's cuts first: the decorated call shapes too.
        let mut cuts = [[0.0_f32; 2]; AFFIX_EACH];
        let cut_count = if underline {
            (engine.decorated(text, style, None, scale, None))
                .map_or(0, |lines| cuts_between(lines, &mut cuts))
        } else {
            0
        };
        let shaped = engine.shape(text, style, None, scale)?;
        let runs = shaped.displayed_runs();
        let total: usize = runs.iter().map(|run| run.located().len()).sum();
        debug_assert!(total <= AFFIX_EACH, "{text:?}: an affix of {total} glyphs");
        let count = total.min(AFFIX_EACH);
        if self.entries.len() >= AFFIXES
            || self.glyphs.len() + count > AFFIX_GLYPHS
            || self.cuts.len() + cut_count > AFFIX_CUTS
        {
            self.clear();
        }
        let row = runs.first().map_or(0, kui_text::GlyphRun::baseline);
        let glyph_start = self.glyphs.len();
        let located = runs.iter().flat_map(kui_text::GlyphRun::located);
        (self.glyphs).extend(located.take(count).map(|(key, [x, y])| (key, [x, y - row])));
        let cut_start = self.cuts.len();
        self.cuts.extend_from_slice(&cuts[..cut_count]);
        let right = reach(shaped);
        // A trailing no-break space is a blank word to cosmic-text: its
        // advance is in the glyphs' reach, not always in the line's.
        let width = shaped.size().width.max(right).ceil() as i32;
        let ink = shaped.ink().map(|[l, t, r, b]| [l, t - row, r, b - row]);
        let color = shaped.has_color_faces();
        let affix = Affix {
            key,
            glyphs: [glyph_start as u16, self.glyphs.len() as u16],
            cuts: [cut_start as u16, self.cuts.len() as u16],
            width,
            right,
            ink,
            color,
        };
        self.last[part] = self.entries.len();
        self.entries.push(affix);
        Some(affix)
    }
}

/// The right edge `shaped`'s furthest glyph reaches, device pixels.
fn reach(shaped: &ShapedText) -> f32 {
    shaped
        .extents()
        .flatten()
        .fold(0.0, |right, [_, x1]| right.max(x1))
}

/// The cuts in `lines`' first underlined run: the gaps of its span its
/// underline's pieces leave, written to `out`; how many.
fn cuts_between(lines: kui_text::Decorated<'_>, out: &mut [[f32; 2]]) -> usize {
    let (Some(Some([start, end])), Some(pieces)) = (
        lines.shaped.extents().next(),
        lines.underline.and_then(|pieces| pieces.runs().next()),
    ) else {
        return 0;
    };
    let mut count = 0;
    let mut x = start;
    let mut cut = |gap: [f32; 2]| {
        if let Some(slot) = out.get_mut(count) {
            *slot = gap;
            count += 1;
        }
    };
    for &[x0, x1] in pieces {
        if x0 > x {
            cut([x, x0]);
        }
        x = x1;
    }
    if end > x {
        cut([x, end]);
    }
    count
}

/// A figure's codes as its body draws: the body's, with each joined
/// affix's beside it.
pub(super) struct Parts {
    codes: [u8; MAX_NUM_BYTES],
    len: usize,
    /// How many of the codes are the joined prefix's.
    pre: usize,
    /// How many are the body's, after the prefix's.
    body: usize,
    /// Whether the prefix and the suffix are joined.
    joins: [bool; 2],
}

impl Parts {
    const fn new() -> Self {
        Self {
            codes: [0; MAX_NUM_BYTES],
            len: 0,
            pre: 0,
            body: 0,
            joins: [false; 2],
        }
    }

    fn codes(&self) -> &[u8] {
        &self.codes[..self.len]
    }

    /// `figure`'s body with the affixes `joins` names joined; with none
    /// (and `false`) when they would pass [`MAX_NUM_BYTES`] codes.
    fn join(&mut self, figure: &Figure, joins: [bool; 2]) -> bool {
        if self.try_join(figure, joins) {
            return true;
        }
        let fits = self.try_join(figure, [false; 2]);
        debug_assert!(fits, "a body holds {MAX_NUM_BYTES} codes at most");
        false
    }

    fn try_join(&mut self, figure: &Figure, joins: [bool; 2]) -> bool {
        self.joins = joins;
        self.len = 0;
        self.body = figure.body().len();
        if joins[0] && !figure.prefix_bytes().is_empty() && !self.put_marks(figure.prefix()) {
            return false;
        }
        self.pre = self.len;
        figure.body().iter().all(|&code| self.put(code))
            && (!joins[1] || figure.suffix_bytes().is_empty() || self.put_marks(figure.suffix()))
    }

    fn put_marks(&mut self, text: &str) -> bool {
        text.chars()
            .all(|c| codes::of(c).is_some_and(|code| self.put(code)))
    }

    fn put(&mut self, code: u8) -> bool {
        let Some(slot) = self.codes.get_mut(self.len) else {
            return false;
        };
        *slot = code;
        self.len += 1;
        true
    }

    /// Which part the code at `at` is of: 0 the prefix, 1 the body, 2 the
    /// suffix.
    const fn part(&self, at: usize) -> usize {
        if at < self.pre {
            0
        } else if at < self.pre + self.body {
            1
        } else {
            2
        }
    }

    /// The codes as `figure` writes them (the body's digits in its digit
    /// system), into `out`, and the byte its decimal mark starts at (the
    /// body's end when it has none).
    fn write<'o>(&self, figure: &Figure, out: &'o mut [u8; WRITTEN_MAX]) -> (&'o str, usize) {
        let digits = figure.digits();
        let decimal = self.pre + figure.decimal_at();
        let mut len = 0;
        let mut decimal_byte = None;
        for (at, &code) in self.codes().iter().enumerate() {
            if at == decimal {
                decimal_byte = Some(len);
            }
            let c = if self.part(at) == 1 {
                digits.char(code)
            } else {
                codes::mark(code).unwrap_or('?')
            };
            len += c.encode_utf8(&mut out[len..]).len();
        }
        let written = std::str::from_utf8(&out[..len]).unwrap_or_default();
        (written, decimal_byte.unwrap_or(len))
    }
}

/// What draws a figure's body.
pub(super) enum Route {
    /// Its style's table, which placed it.
    Table(PlacedNumeric),
    /// The shaper.
    Shaped,
    /// The shaper, the whole figure as one text: an affix holds
    /// right-to-left text ([`Figure::has_rtl_affix`]), so the bidi
    /// algorithm orders the parts.
    Whole,
    /// Nothing: the style is past the engine's table (counted).
    Unknown,
}

/// How `figure` draws in `style` at `scale`: `parts` joined, and on the
/// table's route the body placed in `placed`. `ask` (not in a recheck):
/// a style or mark not proved yet records `node` as a waiter, so it
/// measures and paints again when it lands, and a mark the figure holds
/// is asked for, while the style's table is still pending too (the worker
/// proves in order, so a figure measures again once).
#[allow(clippy::too_many_arguments)]
fn route(
    wt: &mut WindowText,
    node: NodeId,
    ask: bool,
    figure: &Figure,
    style: StyleId,
    scale: f32,
    parts: &mut Parts,
    placed: &mut [GlyphPlace; MAX_NUM_BYTES],
) -> Route {
    let joins = figure.joins();
    let (text_style, table) = match text::resolve_numeric(&wt.engine, style) {
        NumericStyle::Unknown => return Route::Unknown,
        _ if draws_whole(figure, joins) => return route_whole(parts),
        NumericStyle::Ineligible => {
            parts.join(figure, joins);
            return Route::Shaped;
        }
        NumericStyle::Pending => {
            // Digits that are not Latin are shaped whether the table lands
            // or not: nothing to wait for.
            if parts.join(figure, joins) && ask && figure.digits().is_latin() {
                wt.record_numeric_waiter(node);
                ask_marks(&mut wt.engine, style, parts.codes());
            }
            return Route::Shaped;
        }
        NumericStyle::Ready(text_style, table) => (text_style, table),
    };
    if !parts.join(figure, joins) || !figure.digits().is_latin() || table.accepted == 0 {
        return Route::Shaped;
    }
    if let Some(info) = text::place_numeric(table, parts.codes(), text_style, scale, placed) {
        return Route::Table(info);
    }
    route_refused(wt, node, ask, figure, style, scale, parts, placed)
}

/// Whether `figure` is shaped whole ([`Route::Whole`]): an affix drawn
/// apart holds right-to-left text ([`Figure::has_rtl_affix`]), or its
/// digits are right-to-left (N'Ko's, [`DigitSystem::is_rtl`]), so the bidi
/// algorithm orders its parts. An affix joins only when it is written in
/// marks, which are never right-to-left, and a body is shaped with the
/// affixes it joins: a figure whose affixes both join pays one compare. One
/// with an affix apart (a currency, a day period) pays two bit tests more;
/// only a locale that writes right-to-left text has that affix's bytes
/// read ([`kui_locale::AFFIX_MAX`] at most).
///
/// [`DigitSystem::is_rtl`]: kui_locale::DigitSystem::is_rtl
#[inline]
fn draws_whole(figure: &Figure, joins: [bool; 2]) -> bool {
    joins != [true; 2] && (figure.digits().is_rtl() || figure.has_rtl_affix())
}

/// [`route`] for a figure the bidi algorithm orders ([`draws_whole`]): the
/// shaper draws it whole, both affixes with the body (so none is drawn
/// apart: `parts.joins`), whatever the style's table holds, so it waits for
/// nothing.
#[cold]
#[inline(never)]
fn route_whole(parts: &mut Parts) -> Route {
    parts.joins = [true; 2];
    Route::Whole
}

/// Ask for the proof of each mark in `codes` ([`TextEngine::numeric_mark`]:
/// each once per face).
#[cold]
#[inline(never)]
fn ask_marks(engine: &mut TextEngine, style: StyleId, codes: &[u8]) {
    for &(mark, _) in &NUMERIC_MARKS {
        if codes.contains(&mark) {
            engine.numeric_mark(style, mark);
        }
    }
}

/// [`route`] for a figure whose codes the table did not all place: a mark
/// not proved yet is asked for and the body shaped until it lands; a code
/// refused in an affix draws that affix apart, and in the body sends it to
/// the shaper.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn route_refused(
    wt: &mut WindowText,
    node: NodeId,
    ask: bool,
    figure: &Figure,
    style: StyleId,
    scale: f32,
    parts: &mut Parts,
    placed: &mut [GlyphPlace; MAX_NUM_BYTES],
) -> Route {
    let NumericStyle::Ready(_, table) = text::resolve_numeric(&wt.engine, style) else {
        return Route::Shaped;
    };
    let mut joins = parts.joins;
    let (mut pending, mut body_refused) = (false, false);
    for (at, &code) in parts.codes().iter().enumerate() {
        match table.mark(code) {
            MarkStatus::Accepted => {}
            MarkStatus::Pending => pending = true,
            MarkStatus::Rejected => match parts.part(at) {
                0 => joins[0] = false,
                1 => body_refused = true,
                _ => joins[1] = false,
            },
        }
    }
    if pending && ask {
        wt.record_numeric_waiter(node);
        ask_marks(&mut wt.engine, style, parts.codes());
    }
    let joined = parts.join(figure, joins);
    if pending || body_refused || !joined {
        return Route::Shaped;
    }
    let NumericStyle::Ready(text_style, table) = text::resolve_numeric(&wt.engine, style) else {
        return Route::Shaped;
    };
    text::place_numeric(table, parts.codes(), text_style, scale, placed)
        .map_or(Route::Shaped, Route::Table)
}

/// `figure`'s affixes that draw apart from its body, from the cache.
fn apart(
    wt: &mut WindowText,
    figure: &Figure,
    joins: [bool; 2],
    style: StyleId,
    scale: f32,
) -> [Option<Affix>; 2] {
    fn text(bytes: &[u8], joined: bool) -> Option<&[u8]> {
        (!joined && !bytes.is_empty()).then_some(bytes)
    }
    let texts = [
        text(figure.prefix_bytes(), joins[0]),
        text(figure.suffix_bytes(), joins[1]),
    ];
    (wt.affixes).pair(&mut wt.engine, texts, style, scale)
}

/// Where a figure's parts go, device pixels from its left.
#[derive(Clone, Copy)]
struct Geometry {
    /// The body's left: the prefix apart's width.
    body_x: i32,
    /// The suffix apart's left.
    suffix_x: i32,
    /// The figure's width.
    width: f32,
    /// The right edge its furthest glyph reaches: where its lines end.
    right: f32,
}

impl Geometry {
    /// The parts' places, around a body `body_width` wide (whole pixels)
    /// whose furthest glyph reaches `body_right`.
    fn new(apart: &[Option<Affix>; 2], body_width: f32, body_right: f32) -> Self {
        let body_x = apart[0].map_or(0, |prefix| prefix.width);
        let suffix_x = body_x + body_width as i32;
        let width = (suffix_x + apart[1].map_or(0, |suffix| suffix.width)) as f32;
        let right = apart[1].map_or(body_x as f32 + body_right, |suffix| {
            suffix_x as f32 + suffix.right
        });
        Self {
            body_x,
            suffix_x,
            width,
            right,
        }
    }
}

/// The pen position of the glyph at `at` of a placed body, or past its
/// last glyph.
fn pen(placed: &[GlyphPlace], at: usize) -> f32 {
    placed.get(at).map_or_else(
        || placed.last().map_or(0.0, |glyph| glyph.x + glyph.w),
        |glyph| glyph.x,
    )
}

/// The text the shaper draws for `figure` on `route` (not the table's),
/// into `out`, and the byte its decimal mark starts at (the body's end
/// when it has none): its body with each joined affix ([`Parts::write`]),
/// or for [`Route::Whole`] the whole figure as the locale writes it.
fn written<'o>(
    route: &Route,
    figure: &Figure,
    parts: &Parts,
    out: &'o mut [u8; WRITTEN_MAX],
) -> (&'o str, usize) {
    if matches!(route, Route::Whole) {
        (figure.write_utf8(out), figure.decimal_byte())
    } else {
        parts.write(figure, out)
    }
}

/// `figure`'s size in `style` at `scale` (see [`MeasureCx::figure_size`]),
/// in device pixels; `None` for a style past the engine's table.
fn measure_figure(
    wt: &mut WindowText,
    node: NodeId,
    text_call: &mut u8,
    policy: HandlePolicy,
    figure: &Figure,
    style: StyleId,
    scale: f32,
) -> Option<FigureSize> {
    let mut parts = Parts::new();
    let mut placed = [GlyphPlace::default(); MAX_NUM_BYTES];
    let route = route(
        wt,
        node,
        true,
        figure,
        style,
        scale,
        &mut parts,
        &mut placed,
    );
    if matches!(route, Route::Unknown) {
        return None;
    }
    let apart = apart(wt, figure, parts.joins, style, scale);
    let (geometry, height, line_y, decimal) = match route {
        Route::Table(info) => {
            let placed = &placed[..info.len];
            let geometry = Geometry::new(&apart, info.width_px, info.right_px);
            let decimal = pen(placed, parts.pre + figure.decimal_at());
            (geometry, info.height_px, info.line_y, decimal)
        }
        _ => {
            let mut out = [0; WRITTEN_MAX];
            let (written, decimal_byte) = written(&route, figure, &parts, &mut out);
            let WindowText {
                engine,
                node_shapes,
                affixes,
                ..
            } = wt;
            let shaped = text::shape_for_node(
                engine,
                node_shapes,
                node.index() as usize,
                text_call,
                policy,
                written,
                style,
                None,
                scale,
            )?;
            let size = shaped.size();
            let geometry = Geometry::new(&apart, size.width, reach(shaped));
            shaped.caret_stops(written, &mut affixes.stops, &mut affixes.bytes);
            let decimal = (affixes.bytes.iter())
                .position(|&byte| byte as usize == decimal_byte)
                .map_or(size.width, |at| affixes.stops[at]);
            let line_y = shaped.first_baseline().unwrap_or(0.0);
            (geometry, size.height, line_y, decimal)
        }
    };
    let points = |px: f32| px / scale;
    Some(FigureSize {
        width: points(geometry.width),
        height: points(height),
        baseline: points(line_y.trunc()),
        decimal_x: points(geometry.body_x as f32 + decimal),
    })
}

impl MeasureCx<'_> {
    /// The size of `figure` (kui-locale's
    /// [`Fmt::figure`](kui_locale::Fmt::figure)) in `style`, as
    /// [`PaintCx::figure`] draws it, and where its decimal mark starts
    /// ([`FigureSize::decimal_x`]), for decimal alignment.
    ///
    /// The figure is three parts on one row: a prefix apart, its body, a
    /// suffix apart, at whole device pixels each (an affix written in
    /// marks alone joins the body: [`Figure::joins`]). Its body is placed
    /// from `style`'s numeric table, with no shape and no allocation once
    /// the table has landed; each affix apart comes from the window's
    /// affix cache, shaped once per style, scale and text. Before the
    /// table or a mark the body holds has landed, for a style with no
    /// table, or for digits that are not Latin, the body is shaped,
    /// unbounded, through the node's shape path: the same geometry, so
    /// the figure does not move when its table lands. A pending table or
    /// mark makes the node measure again when it lands.
    ///
    /// A figure the bidi algorithm orders, one whose affix apart holds
    /// right-to-left text ([`Figure::has_rtl_affix`]: ar_EG's sign, percent
    /// sign and money) or whose digits are right-to-left (N'Ko's), is not
    /// three parts: it is shaped whole, as one text, through the node's
    /// shape path, as [`PaintCx::text`] would draw it written out, its
    /// width the text's and its decimal mark where the text's caret stops
    /// put it. It takes no table, so it shapes once for each value it
    /// shows, and waits for no landing.
    ///
    /// An unknown style, or a window with no text engine, measures
    /// [`FigureSize::NONE`] (counted as [`Self::numeric`]'s are); a debug
    /// build stops at it.
    #[inline(never)]
    pub fn figure_size(&mut self, figure: &Figure, style: StyleId) -> FigureSize {
        let scale = self.nest.layout.scale;
        let policy = self.handle_policy();
        debug_assert!(
            self.nest.text.is_some(),
            "{:?} measured a figure in a window with no text engine (Config::text)",
            self.node
        );
        let Some(wt) = self.nest.text.as_deref_mut() else {
            self.nest.layout.textless += 1;
            return FigureSize::NONE;
        };
        let size = measure_figure(
            wt,
            self.node,
            &mut self.text_call,
            policy,
            figure,
            style,
            scale,
        );
        debug_assert!(
            size.is_some(),
            "{:?} measured a figure in {style:?}, which the window's engine does not know",
            self.node
        );
        size.unwrap_or(FigureSize::NONE)
    }
}

/// A figure's lines as its paint pushes them: from `origin_px`, on the
/// `line_row` row, to `right` device pixels.
struct Lines {
    origin_px: [i32; 2],
    line_row: i32,
    right: f32,
    scale: f32,
    paint: Paint,
    row: RowIndex,
}

impl Lines {
    /// Push `decoration`'s lines: the underline's pieces between `cuts`
    /// (sorted, device pixels from the figure's left), then the strike,
    /// each across the figure, as the numeric path pushes a figure's.
    fn push(
        &self,
        scratch: &mut Scratch,
        geometry: DecorationGeometry,
        decoration: TextDecoration,
        cuts: &[[f32; 2]],
    ) {
        let left = self.origin_px[0] as f32;
        let x = |px: f32| (left + px) / self.scale;
        let baseline = (self.origin_px[1] + self.line_row) as f32 / self.scale;
        if decoration.underline {
            for [x0, x1] in kui_text::underline_pieces([0.0, self.right], cuts) {
                *scratch.slot() = decoration_record(
                    geometry.underline,
                    [x(x0), x(x1)],
                    baseline,
                    self.paint,
                    self.row,
                );
            }
        }
        if decoration.strikethrough {
            *scratch.slot() = decoration_record(
                geometry.strike,
                [x(0.0), x(self.right)],
                baseline,
                self.paint,
                self.row,
            );
        }
    }
}

/// A figure's cuts, gathered from its parts in order.
struct Cuts {
    list: [[f32; 2]; FIGURE_CUTS],
    len: usize,
}

impl Cuts {
    const fn new() -> Self {
        Self {
            list: [[0.0; 2]; FIGURE_CUTS],
            len: 0,
        }
    }

    fn add(&mut self, cuts: &[[f32; 2]], dx: f32) {
        for &[x0, x1] in cuts {
            if let Some(slot) = self.list.get_mut(self.len) {
                *slot = [x0 + dx, x1 + dx];
                self.len += 1;
            }
        }
    }

    fn list(&self) -> &[[f32; 2]] {
        &self.list[..self.len]
    }
}

/// A figure's glyphs as its paint gathers them: slots and positions from
/// its top left, and their ink's box.
struct Drawn {
    glyphs: [(SlotRef, [i32; 2]); FIGURE_GLYPHS],
    len: usize,
    ink: Option<[i32; 4]>,
}

impl Drawn {
    const fn new() -> Self {
        Self {
            glyphs: [(SlotRef::NULL, [0; 2]); FIGURE_GLYPHS],
            len: 0,
            ink: None,
        }
    }

    fn put(&mut self, slot: SlotRef, at: [i32; 2]) {
        debug_assert!(
            self.len < FIGURE_GLYPHS,
            "a figure of {FIGURE_GLYPHS}+ glyphs"
        );
        if let Some(glyph) = self.glyphs.get_mut(self.len) {
            *glyph = (slot, at);
            self.len += 1;
        }
    }

    fn ink(&mut self, [l, t, r, b]: [i32; 4]) {
        self.ink = Some(self.ink.map_or([l, t, r, b], |[l0, t0, r0, b0]| {
            [l0.min(l), t0.min(t), r0.max(r), b0.max(b)]
        }));
    }

    /// An affix's glyphs and ink, its left at `x`, its baseline on `row`.
    fn affix(&mut self, slots: &mut Slots<'_>, affixes: &Affixes, affix: &Affix, x: i32, row: i32) {
        for &(key, [gx, gy]) in affixes.glyphs_of(affix) {
            self.put(slots.slot(key), [x + gx, row + gy]);
        }
        if let Some([l, t, r, b]) = affix.ink {
            self.ink([x + l, row + t, x + r, row + b]);
        }
    }

    /// Push the glyphs as one run from `origin_px` (the colour pipeline's
    /// when `color`).
    fn push(
        &self,
        scratch: &mut Scratch,
        origin_px: [i32; 2],
        scale: f32,
        paint: Paint,
        row: RowIndex,
        color: bool,
    ) {
        let Some([l, t, r, b]) = self.ink else {
            return;
        };
        let bounds = [
            (origin_px[0] + l) as f32 / scale,
            (origin_px[1] + t) as f32 / scale,
            (origin_px[0] + r) as f32 / scale,
            (origin_px[1] + b) as f32 / scale,
        ];
        let glyphs = self.glyphs[..self.len].iter().map(|&(slot, [gx, gy])| {
            let origin = [
                (origin_px[0] + gx) as f32 / scale,
                (origin_px[1] + gy) as f32 / scale,
            ];
            GlyphRec::new(origin, slot, paint, row).with_common_flags(flags::SNAP)
        });
        let class = if color { 0 } else { Run::SLIM };
        scratch.push_glyph_run(
            row,
            bounds,
            AA_PAD_PX + SNAP_PAD_PX,
            self.len,
            glyphs,
            class,
        );
    }
}

/// The window's glyph slots as a paint takes them: a recheck only reads.
struct Slots<'a> {
    slots: &'a mut crate::paint::slots::LocalSlots,
    recheck: bool,
}

impl Slots<'_> {
    fn slot(&mut self, key: GlyphKey) -> SlotRef {
        if self.recheck {
            self.slots.lookup_readonly(key)
        } else {
            self.slots.slot(key)
        }
    }
}

/// Whether every code of `codes` is a blank: a space or a no-break space.
fn blank(codes: &[u8]) -> bool {
    codes
        .iter()
        .all(|&code| matches!(code, b' ' | codes::NBSP | codes::NNBSP))
}

impl PaintCx<'_> {
    /// Draw `figure` (kui-locale's [`Fmt::figure`](kui_locale::Fmt::figure))
    /// at `at` (local points) in `style`, anchored by `align`, in `paint`,
    /// as [`MeasureCx::figure_size`] measures it: its prefix apart, its
    /// body and its suffix apart in one glyph run (on the colour pipeline
    /// when an affix comes from a colour face), with no shape once its
    /// table and the affixes are warm; a figure the bidi algorithm orders
    /// (an affix of right-to-left text, N'Ko digits), shaped whole as
    /// [`Self::text`] draws it. A decorated style draws its lines across
    /// the whole figure, the underline cut by each part's ink.
    ///
    /// # Panics
    ///
    /// In a debug build when `at` is non-finite, the window has no text
    /// engine, or `style` is unknown.
    #[inline(never)]
    pub fn figure(
        &mut self,
        at: [f32; 2],
        figure: &Figure,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        if !self.measured() {
            return;
        }
        debug_assert!(
            at[0].is_finite() && at[1].is_finite(),
            "{:?} drew a figure at {at:?}: coordinates must be finite",
            self.node
        );
        let (scale, node, recheck) = (self.scale, self.node, self.recheck);
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return;
        };
        let mut parts = Parts::new();
        let mut placed = [GlyphPlace::default(); MAX_NUM_BYTES];
        let route = route(
            wt,
            node,
            !recheck,
            figure,
            style,
            scale,
            &mut parts,
            &mut placed,
        );
        if matches!(route, Route::Unknown) {
            debug_assert!(
                false,
                "{node:?} drew a figure in {style:?}, which the window's engine does not know"
            );
            return;
        }
        let apart = apart(wt, figure, parts.joins, style, scale);
        let decoration =
            (wt.engine.text_style(style)).map_or(TextDecoration::NONE, |s| s.decoration);
        match route {
            Route::Table(info) => {
                self.figure_from_table(
                    at, &parts, &apart, info, &placed, style, decoration, align, paint,
                );
            }
            _ => self.figure_shaped(
                at, &route, figure, &parts, &apart, style, decoration, align, paint,
            ),
        }
    }

    /// [`Self::figure`]'s body from its table.
    #[allow(clippy::too_many_arguments)]
    fn figure_from_table(
        &mut self,
        at: [f32; 2],
        parts: &Parts,
        apart: &[Option<Affix>; 2],
        info: PlacedNumeric,
        placed: &[GlyphPlace; MAX_NUM_BYTES],
        style: StyleId,
        decoration: TextDecoration,
        align: Align2,
        paint: Paint,
    ) {
        let (scale, base, row, recheck) = (self.scale, self.base, self.row, self.recheck);
        if blank(parts.codes()) && apart.iter().flatten().all(|affix| affix.ink.is_none()) {
            return;
        }
        let placed = &placed[..info.len];
        let geometry = Geometry::new(apart, info.width_px, info.right_px);
        let origin_px = anchor_origin_px(base, at, [geometry.width, info.height_px], align, scale);
        let line_row = info.line_y as i32;
        let Some(wt) = self.text.as_deref_mut() else {
            return;
        };
        // The lines go before the glyphs, as a shaped run's do.
        if decoration != TextDecoration::NONE
            && let Some(strokes) = wt.engine.decoration_geometry(style)
        {
            let mut cuts = Cuts::new();
            if decoration.underline {
                if let Some(prefix) = &apart[0] {
                    cuts.add(wt.affixes.cuts_of(prefix), 0.0);
                }
                let mut list = [[0.0_f32; 2]; MAX_NUM_BYTES];
                let body = (wt.engine).numeric_underline_cuts(
                    style,
                    parts.codes(),
                    placed,
                    info.device_size,
                    scale,
                    info.line_y,
                    &mut list,
                );
                cuts.add(body, geometry.body_x as f32);
                if let Some(suffix) = &apart[1] {
                    cuts.add(wt.affixes.cuts_of(suffix), geometry.suffix_x as f32);
                }
            }
            let lines = Lines {
                origin_px,
                line_row,
                right: geometry.right,
                scale,
                paint,
                row,
            };
            lines.push(self.scratch, strokes, decoration, cuts.list());
        }
        let NumericStyle::Ready(_, table) = text::resolve_numeric(&wt.engine, style) else {
            return;
        };
        let envelope = WindowText::numeric_ink_envelope_in(
            &wt.fonts,
            &mut wt.numeric_ink,
            style,
            table,
            info.device_size,
            scale,
        );
        let mut slots = Slots {
            slots: &mut wt.slots,
            recheck,
        };
        let mut drawn = Drawn::new();
        if let Some(prefix) = &apart[0] {
            drawn.affix(&mut slots, &wt.affixes, prefix, 0, line_row);
        }
        let mut span = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        for place in placed {
            let (key, [gx, gy]) = table.locate(place, info.device_size, scale, info.line_y);
            let gx = geometry.body_x + gx;
            drawn.put(slots.slot(key), [gx, gy]);
            span = [
                span[0].min(gx),
                span[1].min(gy),
                span[2].max(gx),
                span[3].max(gy),
            ];
        }
        if !blank(parts.codes())
            && let Some([l, t, r, b]) = envelope
            && !placed.is_empty()
        {
            drawn.ink([span[0] + l, span[1] + t, span[2] + r, span[3] + b]);
        }
        if let Some(suffix) = &apart[1] {
            drawn.affix(&mut slots, &wt.affixes, suffix, geometry.suffix_x, line_row);
        }
        let color = apart.iter().flatten().any(|affix| affix.color);
        drawn.push(self.scratch, origin_px, scale, paint, row, color);
    }

    /// [`Self::figure`]'s body shaped, through the node's shape path.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn figure_shaped(
        &mut self,
        at: [f32; 2],
        route: &Route,
        figure: &Figure,
        parts: &Parts,
        apart: &[Option<Affix>; 2],
        style: StyleId,
        decoration: TextDecoration,
        align: Align2,
        paint: Paint,
    ) {
        let (scale, base, row, recheck, node) =
            (self.scale, self.base, self.row, self.recheck, self.node);
        let mut out = [0; WRITTEN_MAX];
        let written = if matches!(route, Route::Whole) {
            figure.write_utf8(&mut out)
        } else {
            parts.write(figure, &mut out).0
        };
        let Some(wt) = self.text.as_deref_mut() else {
            return;
        };
        let policy = if recheck {
            HandlePolicy::ReadOnly
        } else {
            HandlePolicy::Commit
        };
        let WindowText {
            engine,
            node_shapes,
            slots,
            affixes,
            ..
        } = wt;
        let Some((handle, shaped)) = text::shape_for_node_handle(
            engine,
            node_shapes,
            node.index() as usize,
            &mut self.text_call,
            policy,
            written,
            style,
            None,
            scale,
        ) else {
            debug_assert!(
                false,
                "{node:?} drew a figure in {style:?}, which the window's engine does not know"
            );
            return;
        };
        let size = shaped.size();
        let geometry = Geometry::new(apart, size.width, reach(shaped));
        let origin_px = anchor_origin_px(base, at, [geometry.width, size.height], align, scale);
        let runs = shaped.displayed_runs();
        let line_row = runs.first().map_or(0, kui_text::GlyphRun::baseline);
        let mut slots = Slots { slots, recheck };
        let mut drawn = Drawn::new();
        if let Some(prefix) = &apart[0] {
            drawn.affix(&mut slots, affixes, prefix, 0, line_row);
        }
        for (key, [gx, gy]) in runs.iter().flat_map(kui_text::GlyphRun::located) {
            drawn.put(slots.slot(key), [geometry.body_x + gx, gy]);
        }
        if let Some([l, t, r, b]) = shaped.ink() {
            drawn.ink([geometry.body_x + l, t, geometry.body_x + r, b]);
        }
        if let Some(suffix) = &apart[1] {
            drawn.affix(&mut slots, affixes, suffix, geometry.suffix_x, line_row);
        }
        let color = shaped.has_color_faces() || apart.iter().flatten().any(|affix| affix.color);
        if drawn.ink.is_none() {
            return;
        }
        if decoration != TextDecoration::NONE
            && let Some(strokes) = engine.decoration_geometry(style)
        {
            let mut cuts = Cuts::new();
            if decoration.underline {
                if let Some(prefix) = &apart[0] {
                    cuts.add(affixes.cuts_of(prefix), 0.0);
                }
                let mut body = [[0.0_f32; 2]; FIGURE_CUTS];
                let count = engine
                    .decorated_shape(handle, style, scale)
                    .map_or(0, |shape| cuts_between(shape, &mut body));
                cuts.add(&body[..count], geometry.body_x as f32);
                if let Some(suffix) = &apart[1] {
                    cuts.add(affixes.cuts_of(suffix), geometry.suffix_x as f32);
                }
            }
            let lines = Lines {
                origin_px,
                line_row,
                right: geometry.right,
                scale,
                paint,
                row,
            };
            lines.push(self.scratch, strokes, decoration, cuts.list());
        }
        drawn.push(self.scratch, origin_px, scale, paint, row, color);
    }
}

impl Phases {
    /// Ask for the proof of the marks `figure`'s body holds (and its
    /// joined affixes', [`Figure::joins`]) in `style`, before a figure
    /// draws them, so they are proved, after the style's own table, while
    /// the first frames lay out. A mark is proved once per face; asking
    /// again costs a short scan. A style with no table, an unknown style,
    /// a window with no text engine, or a figure the bidi algorithm orders
    /// (shaped whole: an affix of right-to-left text, N'Ko digits) asks
    /// for nothing.
    ///
    /// Meant for what installs or changes a window's locale, once for each
    /// numeric style in use, with that locale's sample figures; nothing
    /// calls it yet, and apps need not. A figure whose mark is not proved
    /// yet still draws at once, through the shaper, and moves to its table
    /// when the proof lands.
    pub fn prepare_figure(&mut self, figure: &Figure, style: StyleId) {
        let Some(wt) = self.text.as_deref_mut() else {
            return;
        };
        let joins = figure.joins();
        // A figure shaped whole takes no table, so it has no mark to prove.
        if draws_whole(figure, joins) {
            return;
        }
        let mut parts = Parts::new();
        parts.join(figure, joins);
        ask_marks(&mut wt.engine, style, parts.codes());
    }
}

#[cfg(test)]
mod tests {
    use kui_locale::testing::fixture;
    use kui_locale::{Currency, Fixed, Fmt, Locale};
    use kui_text::{FontLibrary, TextStyle};

    use super::*;

    fn engine() -> (TextEngine, StyleId) {
        let library: FontLibrary = kui_text::testing::plex_sans();
        let mut engine = TextEngine::new(&library);
        let style = engine.style(&TextStyle::default().font_size(13.0).numeric());
        (engine, style)
    }

    fn locale(id: &str) -> Locale {
        Locale::from_raw(&fixture(id).raw).0
    }

    /// `text`'s affix as a prefix, shaped on a miss.
    fn get(
        affixes: &mut Affixes,
        engine: &mut TextEngine,
        text: &str,
        style: StyleId,
        scale: f32,
    ) -> Option<Affix> {
        affixes.get(engine, 0, text.as_bytes(), style, scale)
    }

    #[test]
    fn the_cache_keeps_64_affixes_then_starts_again() {
        let (mut engine, style) = engine();
        let mut affixes = Affixes::default();
        for n in 0..AFFIXES {
            assert!(get(&mut affixes, &mut engine, &format!("A{n}"), style, 1.0).is_some());
        }
        assert_eq!((affixes.len(), affixes.misses), (AFFIXES, AFFIXES as u64));
        let shapes = engine.shape_invocations();
        for n in (0..AFFIXES).rev() {
            get(&mut affixes, &mut engine, &format!("A{n}"), style, 1.0);
        }
        assert_eq!(engine.shape_invocations(), shapes, "a hit shapes nothing");
        assert_eq!(
            (affixes.lookups, affixes.misses),
            (2 * AFFIXES as u64, AFFIXES as u64)
        );
        get(&mut affixes, &mut engine, "B", style, 1.0);
        assert_eq!(affixes.len(), 1, "one more starts the list again");
    }

    /// A suffix's miss that clears a full list leaves no prefix found
    /// before it holding ranges the clear dropped: the prefix is found
    /// again, and each part draws its own glyphs.
    #[test]
    fn a_clear_between_the_parts_finds_the_prefix_again() {
        let (mut engine, style) = engine();
        let texts = [Some(b"$".as_slice()), Some("\u{a0}USD".as_bytes())];
        let mut fresh = Affixes::default();
        let [prefix, suffix] = fresh.pair(&mut engine, texts, style, 1.0);
        let want = (
            fresh.glyphs_of(&prefix.unwrap()).to_vec(),
            fresh.glyphs_of(&suffix.unwrap()).to_vec(),
        );
        let mut affixes = Affixes::default();
        get(&mut affixes, &mut engine, "$", style, 1.0);
        for n in 1..AFFIXES {
            get(&mut affixes, &mut engine, &format!("A{n}"), style, 1.0);
        }
        assert_eq!(affixes.len(), AFFIXES);
        let epoch = affixes.epoch;
        let [prefix, suffix] = affixes.pair(&mut engine, texts, style, 1.0);
        assert_eq!(
            affixes.epoch,
            epoch + 1,
            "the suffix's miss cleared the list"
        );
        let (prefix, suffix) = (prefix.unwrap(), suffix.unwrap());
        assert_eq!(
            (
                affixes.glyphs_of(&prefix).to_vec(),
                affixes.glyphs_of(&suffix).to_vec()
            ),
            want
        );
        assert_eq!(affixes.len(), 2);
    }

    #[test]
    fn the_glyph_list_is_held_to_its_bound() {
        let (mut engine, style) = engine();
        let mut affixes = Affixes::default();
        // 24 glyphs each: 16 fill the list.
        for n in 0..AFFIX_GLYPHS / 24 {
            let affix = get(
                &mut affixes,
                &mut engine,
                &format!("ABCDEFGHIJKLMNOPQRSTUV{n:02}"),
                style,
                1.0,
            );
            assert_eq!(affix.map(|affix| affixes.glyphs_of(&affix).len()), Some(24));
        }
        assert_eq!(affixes.glyphs.len(), AFFIX_GLYPHS);
        get(&mut affixes, &mut engine, "Z", style, 1.0);
        assert_eq!((affixes.len(), affixes.glyphs.len()), (1, 1));
    }

    #[test]
    fn a_scale_is_part_of_the_key() {
        let (mut engine, style) = engine();
        let mut affixes = Affixes::default();
        let one = get(&mut affixes, &mut engine, "$", style, 1.0).unwrap();
        let two = get(&mut affixes, &mut engine, "$", style, 2.0).unwrap();
        assert_eq!(affixes.misses, 2);
        assert!(two.width > one.width, "{one:?} {two:?}");
        assert_eq!(
            get(&mut affixes, &mut engine, "$", style, 1.0)
                .unwrap()
                .width,
            one.width
        );
        assert_eq!(affixes.misses, 2);
    }

    #[test]
    fn a_trailing_no_break_space_keeps_its_width() {
        let (mut engine, style) = engine();
        let mut affixes = Affixes::default();
        for scale in [1.0, 2.0] {
            for bare in ["\u{20ac}", "CHF"] {
                let spaced = format!("{bare}\u{a0}");
                let bare = get(&mut affixes, &mut engine, bare, style, scale).unwrap();
                let spaced = get(&mut affixes, &mut engine, &spaced, style, scale).unwrap();
                assert!(spaced.width > bare.width, "{scale}x: {spaced:?} {bare:?}");
            }
        }
    }

    #[test]
    fn an_affix_written_in_marks_joins_the_body() {
        let minus = Fmt::number(Fixed::new(-123_450, 2)).figure(&locale("sv_SE"));
        assert_eq!(minus.joins(), [true, true]);
        let mut parts = Parts::new();
        assert!(parts.join(&minus, minus.joins()));
        assert_eq!((parts.pre, parts.codes()[0]), (1, codes::MINUS));
        assert_eq!(&parts.codes()[1..], minus.body());
        let mut out = [0; WRITTEN_MAX];
        let (written, decimal) = parts.write(&minus, &mut out);
        assert_eq!(written, minus.to_string());
        assert!(written[decimal..].starts_with(','), "{written:?} {decimal}");

        let usd =
            Fmt::money(Fixed::new(123_450, 2), Currency::code(*b"USD")).figure(&locale("en_US"));
        assert_eq!(usd.joins(), [false, true]);
        assert!(parts.join(&usd, usd.joins()));
        assert_eq!((parts.pre, parts.codes()), (0, usd.body()));
        let (written, decimal) = parts.write(&usd, &mut out);
        assert_eq!((written, &written[decimal..]), ("1,234.50", ".50"));
    }
}
