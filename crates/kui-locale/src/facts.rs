//! [`Locale`]: the immutable value KUI formats with, derived from
//! [`RawFacts`] ([`Locale::from_raw`]) or set field by field
//! ([`Locale::builder`]).
//!
//! Derivation runs here, on any platform: the marks become body codes, the
//! digits a [`DigitSystem`], each number style's affixes are split at their
//! `¤` slot, the currencies are sorted into a table with their spacing
//! bits, the date and time patterns are compiled (`date`). What cannot be
//! derived takes a named fallback, reported in [`Fallbacks`] for the caller
//! to log.

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::MAX_SCALE;
use crate::date::{self, DateForm, Dates};
use crate::figure::{self, AFFIX_MAX, DigitSystem, codes};
use crate::raw::{CurrencyFacts, NumberStyle, RawFacts, StyleFacts};
use crate::samples::{RELATIVE_DAYS, RELATIVE_NAMED};

/// An ISO 4217 currency code (`Currency::code(*b"EUR")`).
///
/// Ordered as its letters are.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Currency(u32);

impl Currency {
    /// `XXX`, ISO 4217's "no currency": the currency of a locale whose
    /// region has none.
    pub const NONE: Self = Self::code(*b"XXX");

    /// The currency of a three-letter code; the letters are taken as
    /// given (see [`Self::parse`] for a checked one).
    #[must_use]
    pub const fn code(code: [u8; 3]) -> Self {
        Self((code[0] as u32) << 16 | (code[1] as u32) << 8 | code[2] as u32)
    }

    /// The currency of `code`, if it is three ASCII capital letters.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        let bytes: [u8; 3] = code.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(u8::is_ascii_uppercase)
            .then(|| Self::code(bytes))
    }

    /// The code's three letters.
    #[must_use]
    pub const fn letters(self) -> [u8; 3] {
        [(self.0 >> 16) as u8, (self.0 >> 8) as u8, self.0 as u8]
    }

    /// The currency's decimals where a locale lists none for it: macOS
    /// 27.2's for the currencies in common use, else 2.
    #[must_use]
    pub fn default_digits(self) -> u8 {
        DIGITS_NOT_TWO
            .binary_search_by_key(&self, |&(code, _)| Self::code(code))
            .map_or(2, |i| DIGITS_NOT_TWO[i].1)
    }
}

/// A code's letters as text; `???` for a code that is not ASCII, so a code
/// brings a figure no text its locale does not write
/// ([`figure::digit_byte`]).
pub(crate) fn code_text(letters: &[u8; 3]) -> &str {
    if letters.is_ascii() {
        std::str::from_utf8(letters).unwrap_or("???")
    } else {
        "???"
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(code_text(&self.letters()))
    }
}

impl fmt::Debug for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Currency({self})")
    }
}

/// The currencies in common use whose decimals are not 2, as macOS 27.2
/// gives them (CLDR's), sorted by code.
const DIGITS_NOT_TWO: [([u8; 3], u8); 40] = [
    (*b"AFN", 0),
    (*b"ALL", 0),
    (*b"BHD", 3),
    (*b"BIF", 0),
    (*b"CLP", 0),
    (*b"COP", 0),
    (*b"DJF", 0),
    (*b"GNF", 0),
    (*b"HUF", 0),
    (*b"IDR", 0),
    (*b"IQD", 0),
    (*b"IRR", 0),
    (*b"ISK", 0),
    (*b"JOD", 3),
    (*b"JPY", 0),
    (*b"KMF", 0),
    (*b"KPW", 0),
    (*b"KRW", 0),
    (*b"KWD", 3),
    (*b"LAK", 0),
    (*b"LBP", 0),
    (*b"LYD", 3),
    (*b"MGA", 0),
    (*b"MMK", 0),
    (*b"OMR", 3),
    (*b"PKR", 0),
    (*b"PYG", 0),
    (*b"RSD", 0),
    (*b"RWF", 0),
    (*b"SLL", 0),
    (*b"SOS", 0),
    (*b"SYP", 0),
    (*b"TND", 3),
    (*b"UGX", 0),
    (*b"VND", 0),
    (*b"VUV", 0),
    (*b"XAF", 0),
    (*b"XOF", 0),
    (*b"XPF", 0),
    (*b"YER", 0),
];

/// One currency as a locale writes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CurrencyInfo<'a> {
    /// The code.
    pub code: Currency,
    /// The symbol the locale writes (`€`, `CHF`, `CA$`).
    pub symbol: &'a str,
    /// The name in the locale's language; empty when the OS has none, or
    /// past the 64 KB of text a locale keeps (the names go in last).
    pub name: &'a str,
    /// The default number of decimals.
    pub digits: u8,
    /// Whether the OS lists it among the currencies in common use.
    pub common: bool,
    /// Whether the symbol's first and last characters are symbols or
    /// separators: an edge that is neither gets U+00A0 next to a digit.
    pub symbol_edges: [bool; 2],
}

/// The named fallbacks a derivation took, for the caller to log once.
///
/// A set: [`Locale::from_raw`] returns the ones the raw facts forced, and
/// [`Locale::from_raw_with`] takes ones to force (the host's self-check,
/// when the OS writes a form differently). Each date and time form has its
/// own ([`Self::date`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Fallbacks(u32);

// Each of the twelve forms has its bit, in `DateForm::ALL`'s order, and
// `DATES` holds them all.
const _: () = {
    let mut all = 0;
    let mut i = 0;
    while i < DateForm::ALL.len() {
        assert!(DateForm::ALL[i] as usize == i);
        all |= Fallbacks::date(DateForm::ALL[i]).0;
        i += 1;
    }
    assert!(all == Fallbacks::DATES.0);
};

impl Fallbacks {
    /// None taken.
    pub const NONE: Self = Self(0);
    /// The digits were not ten consecutive code points of a system KUI
    /// writes: ASCII digits.
    pub const DIGITS: Self = Self(1);
    /// A decimal or grouping mark a body cannot hold: that pair (numbers'
    /// or money's) takes the other's marks, and `.` and `,` when neither
    /// pair holds.
    pub const MARKS: Self = Self(1 << 1);
    /// The decimal style: the locale's marks, ASCII digits, primary
    /// grouping only and a plain minus. A locale has one digit system, so
    /// every style then writes ASCII digits, and [`Self::DIGITS`] is
    /// reported too when the locale's digits were others.
    pub const DECIMAL: Self = Self(1 << 2);
    /// The percent style: the decimal style's grouping with the percent
    /// sign after.
    pub const PERCENT: Self = Self(1 << 3);
    /// The currency style: the decimal style's grouping with the ISO code
    /// and U+00A0 in front.
    pub const CURRENCY: Self = Self(1 << 4);
    /// The accounting style: the currency style.
    pub const ACCOUNTING: Self = Self(1 << 5);
    /// A day period changed: a flexible one (`B`, `b`) became AM or PM, or
    /// the hours became 24-hour where no AM and PM could be written.
    /// Reported only.
    pub const DAY_PERIOD: Self = Self(1 << 6);
    /// A date field KUI does not write (a week, a quarter, a zone) was
    /// dropped with the literal that joins it. Reported only.
    pub const FIELD: Self = Self(1 << 7);
    /// Every date and time form's fallback ([`Self::date`]): a set
    /// `contains` it only when every form fell back; [`Self::intersects`]
    /// asks whether any did.
    pub const DATES: Self = Self(0xfff << 8);
    /// Date ranges: one or more interval skeletons (`yMMMd`, `yMd`, `MMMd`)
    /// could not be recovered or failed round-trip verification (or was
    /// forced), and affected forms use `{start} – {end}`; or a recovered
    /// `yMMMd` or `yMd` has no one-day pattern (`tpl.yMMMd`, `tpl.yMd`),
    /// and a range of one day is written as [`date`](crate::date()) does.
    pub const RANGES: Self = Self(1 << 20);

    const NAMES: [(Self, &'static str); 21] = [
        (Self::DIGITS, "digits"),
        (Self::MARKS, "marks"),
        (Self::DECIMAL, "decimal"),
        (Self::PERCENT, "percent"),
        (Self::CURRENCY, "currency"),
        (Self::ACCOUNTING, "accounting"),
        (Self::DAY_PERIOD, "day period"),
        (Self::FIELD, "date field"),
        (Self::date(DateForm::Numeric), "numeric date"),
        (Self::date(DateForm::Medium), "medium date"),
        (Self::date(DateForm::Long), "long date"),
        (Self::date(DateForm::Full), "full date"),
        (Self::date(DateForm::MonthDay), "month and day"),
        (Self::date(DateForm::YearMonth), "month and year"),
        (Self::date(DateForm::Year), "year"),
        (Self::date(DateForm::WeekdayShort), "short weekday"),
        (Self::date(DateForm::WeekdayLong), "weekday"),
        (Self::date(DateForm::Time), "time"),
        (Self::date(DateForm::TimeSeconds), "time with seconds"),
        (Self::date(DateForm::DateTime), "date and time"),
        (Self::RANGES, "date ranges"),
    ];

    /// The fallback of a number style.
    #[must_use]
    pub const fn style(style: NumberStyle) -> Self {
        match style {
            NumberStyle::Decimal => Self::DECIMAL,
            NumberStyle::Percent => Self::PERCENT,
            NumberStyle::Currency => Self::CURRENCY,
            NumberStyle::Accounting => Self::ACCOUNTING,
        }
    }

    /// The fallback of a date or time form: its own pattern not used,
    /// because it did not compile (missing, past the ops a pattern holds,
    /// or naming names the locale lacks), its widest output would not fit
    /// [`DateText`](crate::DateText), or it was forced. A date takes the
    /// medium date's pattern (unless the medium date fell back too), then
    /// ISO 8601's; the medium date, a time or a date and time takes ISO
    /// 8601's. So a month and day, a year or a weekday that falls back
    /// writes the whole date.
    #[must_use]
    pub const fn date(form: DateForm) -> Self {
        Self(1 << (8 + form as u32))
    }

    /// The date and time forms whose fallback is in the set.
    pub fn date_forms(self) -> impl Iterator<Item = DateForm> {
        DateForm::ALL
            .into_iter()
            .filter(move |&form| self.contains(Self::date(form)))
    }

    /// Whether every fallback in `other` is in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any fallback in `other` is in `self`.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Both sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether none was taken.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The names of the fallbacks taken, for a log line.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .into_iter()
            .filter(move |&(f, _)| self.contains(f))
            .map(|(_, name)| name)
    }
}

impl std::ops::BitOr for Fallbacks {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

impl std::ops::BitOrAssign for Fallbacks {
    fn bitor_assign(&mut self, other: Self) {
        *self = self.union(other);
    }
}

impl fmt::Debug for Fallbacks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.names()).finish()
    }
}

/// A run of [`Facts::text`], whose first 64 KB a span reaches (§6.1's
/// memory row: four bytes a span).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Span {
    pub(crate) start: u16,
    pub(crate) len: u16,
}

impl Span {
    /// The run of `len` bytes from `start`; both within [`TEXT_MAX`].
    pub(crate) const fn new(start: usize, len: usize) -> Self {
        debug_assert!(start + len <= TEXT_MAX);
        Self {
            start: start as u16,
            len: len as u16,
        }
    }
}

/// The most text a locale holds: what a [`Span`] reaches.
pub(crate) const TEXT_MAX: usize = u16::MAX as usize;

/// One affix: its text with the `¤` taken out, and where the `¤` was.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Affix {
    pub(crate) text: Span,
    /// The byte index in `text` where the currency goes.
    pub(crate) slot: Option<u8>,
}

/// A number style, derived.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Style {
    /// Prefix and suffix of a positive number.
    pub(crate) positive: [Affix; 2],
    /// Of a negative number.
    pub(crate) negative: [Affix; 2],
    /// Of a positive number shown with its sign: the negative affixes with
    /// the plus sign in place of the minus.
    pub(crate) plus: [Affix; 2],
    /// Digits in the group next to the decimal mark; 0 for no grouping.
    pub(crate) primary: u8,
    /// Digits in each further group.
    pub(crate) secondary: u8,
    /// The symbol is always the ISO code (the currency fallback).
    pub(crate) iso: bool,
}

/// One currency of the table, in 12 bytes (§6.1's memory row): the code
/// and a byte of decimals and flags in one word, two spans.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Entry {
    /// The code's [`Currency`] value (bits 8-31), so a search probe reads
    /// it with one load and a shift; the decimals (bits 0-4), common (5),
    /// the symbol's edges (6, 7).
    packed: u32,
    pub(crate) symbol: Span,
    name: Span,
}

// The decimals take five bits of `Entry::bits`.
const _: () = assert!(MAX_SCALE < 32);

impl Entry {
    fn new(code: Currency, digits: u8, common: bool, edges: [bool; 2]) -> Self {
        let bits = digits.min(MAX_SCALE)
            | u8::from(common) << 5
            | u8::from(edges[0]) << 6
            | u8::from(edges[1]) << 7;
        Self {
            packed: code.0 << 8 | u32::from(bits),
            symbol: Span::default(),
            name: Span::default(),
        }
    }

    pub(crate) const fn code(&self) -> Currency {
        Currency(self.packed >> 8)
    }

    /// The decimals and flags byte.
    const fn bits(&self) -> u8 {
        self.packed as u8
    }

    /// The default number of decimals.
    pub(crate) const fn digits(&self) -> u8 {
        self.bits() & 0x1f
    }

    const fn common(&self) -> bool {
        self.bits() & 1 << 5 != 0
    }

    /// Whether the symbol's first and last characters are symbols or
    /// separators.
    pub(crate) const fn edges(&self) -> [bool; 2] {
        [self.bits() & 1 << 6 != 0, self.bits() & 1 << 7 != 0]
    }
}

/// Everything a [`Locale`] holds but its epoch: what [`Locale::same_facts`]
/// compares.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Facts {
    id: Span,
    language: Span,
    region: Span,
    decimal: char,
    grouping: char,
    /// The decimal and grouping marks' codes, numbers then money; a
    /// grouping code of 0 groups nothing.
    marks: [[u8; 2]; 2],
    minimum_grouping: u8,
    digits: DigitSystem,
    /// The byte its figures hold: the digit system, and whether anything in
    /// `text` is right-to-left ([`figure::digit_byte`]).
    figure_digits: u8,
    /// The minus, plus and percent signs as the locale writes them on
    /// their own (bidi marks included): what a parser takes besides the
    /// common forms.
    signs: [Span; 3],
    /// Each sign's first character that is no bidi mark: the one a parser
    /// reads.
    sign_chars: [char; 3],
    styles: [Style; 4],
    currency: Currency,
    currencies: Vec<Entry>,
    /// The locale's own currency's index in `currencies`; `u16::MAX` when
    /// the table does not list it.
    own: u16,
    compact: Option<[Span; 4]>,
    /// Whether money writes compact amounts: [`Self::compact`], and room
    /// for its longest letter before every money suffix.
    compact_money: bool,
    dates: Dates,
    text: String,
}

/// The process-wide counter that gives each [`Locale`] its epoch.
static EPOCH: AtomicU64 = AtomicU64::new(1);

/// The locale KUI formats with: marks, digits, number styles and
/// currencies.
///
/// Immutable; shared as `Arc<Locale>`. Two are equal when they are the same
/// value (by epoch, a process-wide counter); [`Self::same_facts`] compares
/// what they hold.
pub struct Locale {
    epoch: u64,
    facts: Facts,
}

impl Locale {
    /// Today's behaviour: `.` decimal, `,` in groups of three, ASCII
    /// digits, ISO codes in front of amounts (`USD 1,234.50`). The value a
    /// window starts with, and the one off macOS.
    #[must_use]
    pub fn ascii() -> Arc<Self> {
        static ASCII: OnceLock<Arc<Locale>> = OnceLock::new();
        ASCII
            .get_or_init(|| Arc::new(Self::from_raw(&ascii_raw()).0))
            .clone()
    }

    /// The locale derived from `raw`, and the fallbacks it took.
    #[must_use]
    pub fn from_raw(raw: &RawFacts) -> (Self, Fallbacks) {
        Self::from_raw_with(raw, Fallbacks::NONE)
    }

    /// [`Self::from_raw`], with `force`'s fallbacks taken whatever `raw`
    /// says: the host's self-check names the forms the OS writes otherwise.
    /// The digits, the marks, the number styles and each date and time form
    /// can be forced; the day period and date field fallbacks are reported
    /// only. A self-check that forces the time forces the time with seconds
    /// and the date and time with it, so the clocks agree.
    #[must_use]
    pub fn from_raw_with(raw: &RawFacts, force: Fallbacks) -> (Self, Fallbacks) {
        derive(raw, force, &Compact::ByRegion)
    }

    /// A builder that starts from [`Self::ascii`]'s facts.
    #[must_use]
    pub fn builder() -> LocaleBuilder {
        LocaleBuilder::from_raw(ascii_raw())
    }

    /// The process-wide counter this value was made at.
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The identifier (`de_DE`).
    #[must_use]
    pub fn id(&self) -> &str {
        self.text(self.facts.id)
    }

    /// The language code (`de`).
    #[must_use]
    pub fn language(&self) -> &str {
        self.text(self.facts.language)
    }

    /// The region code (`DE`); empty when the locale names none.
    #[must_use]
    pub fn region(&self) -> &str {
        self.text(self.facts.region)
    }

    /// The locale's own currency, [`Currency::NONE`] when its region has
    /// none.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.facts.currency
    }

    /// The numbers' decimal mark.
    #[must_use]
    pub const fn decimal(&self) -> char {
        self.facts.decimal
    }

    /// The numbers' grouping mark; U+0000 when they group nothing.
    #[must_use]
    pub const fn grouping(&self) -> char {
        self.facts.grouping
    }

    /// The digits the locale writes.
    #[must_use]
    pub const fn digits(&self) -> DigitSystem {
        self.facts.digits
    }

    /// The minus sign as the locale writes it on its own (`-`; `\u{2212}`
    /// in fi; ar_EG's carries U+061C), `-` when the OS gave none.
    #[must_use]
    pub fn minus(&self) -> &str {
        self.text(self.facts.signs[0])
    }

    /// The plus sign, as [`Self::minus`].
    #[must_use]
    pub fn plus(&self) -> &str {
        self.text(self.facts.signs[1])
    }

    /// The percent sign, as [`Self::minus`] (`%`; ar_EG's `٪` with
    /// U+061C).
    #[must_use]
    pub fn percent(&self) -> &str {
        self.text(self.facts.signs[2])
    }

    /// The compact suffixes (`K`, `M`, `B`, `T`) for thousands to
    /// trillions, when the locale writes compact numbers.
    #[must_use]
    pub fn compact_suffixes(&self) -> Option<[&str; 4]> {
        self.facts.compact.map(|spans| spans.map(|s| self.text(s)))
    }

    /// The compact suffixes money writes
    /// ([`Fmt::compact_money`](crate::Fmt::compact_money)):
    /// [`Self::compact_suffixes`] when the longest fits before every money
    /// suffix with the suffix's own text and an ISO code in its currency's
    /// place, else none, and every amount is written in full. One answer
    /// for the locale, so an axis is compact in every label or in none.
    #[must_use]
    pub fn compact_money_suffixes(&self) -> Option<[&str; 4]> {
        if self.facts.compact_money {
            self.compact_suffixes()
        } else {
            None
        }
    }

    /// The currency `code` as the locale writes it, if its table lists it.
    #[must_use]
    pub fn currency_info(&self, code: Currency) -> Option<CurrencyInfo<'_>> {
        self.entry(code).map(|e| self.info(e))
    }

    /// The decimals an amount in `code` shows by default.
    #[must_use]
    pub fn currency_digits(&self, code: Currency) -> u8 {
        self.entry(code)
            .map_or_else(|| code.default_digits(), Entry::digits)
    }

    /// Every currency the locale lists, by code.
    pub fn currencies(&self) -> impl ExactSizeIterator<Item = CurrencyInfo<'_>> {
        self.facts.currencies.iter().map(|e| self.info(e))
    }

    /// Whether the two hold the same facts, whatever their epochs.
    #[must_use]
    pub fn same_facts(&self, other: &Self) -> bool {
        self.facts == other.facts
    }

    fn info<'a>(&'a self, e: &Entry) -> CurrencyInfo<'a> {
        CurrencyInfo {
            code: e.code(),
            symbol: self.text(e.symbol),
            name: self.text(e.name),
            digits: e.digits(),
            common: e.common(),
            symbol_edges: e.edges(),
        }
    }

    pub(crate) fn entry(&self, code: Currency) -> Option<&Entry> {
        let table = &self.facts.currencies;
        // The locale's own currency, most asked for, without a search.
        if code == self.facts.currency {
            return table.get(usize::from(self.facts.own));
        }
        table
            .binary_search_by_key(&code, Entry::code)
            .ok()
            .map(|i| &table[i])
    }

    /// The dates' patterns, names and words.
    pub(crate) const fn dates(&self) -> &Dates {
        &self.facts.dates
    }

    /// The digit byte its figures hold ([`figure::digit_byte`]).
    #[inline]
    pub(crate) const fn figure_digits(&self) -> u8 {
        self.facts.figure_digits
    }

    /// The text every span points into.
    pub(crate) fn arena(&self) -> &str {
        &self.facts.text
    }

    pub(crate) fn text(&self, span: Span) -> &str {
        let start = usize::from(span.start);
        self.facts
            .text
            .get(start..start + usize::from(span.len))
            .unwrap_or_default()
    }

    pub(crate) const fn style(&self, style: NumberStyle) -> &Style {
        &self.facts.styles[style as usize]
    }

    /// The decimal and grouping codes: money's or the numbers'.
    pub(crate) const fn marks(&self, money: bool) -> [u8; 2] {
        self.facts.marks[money as usize]
    }

    /// The minus, plus and percent signs' first characters that are no
    /// bidi mark.
    pub(crate) const fn sign_chars(&self) -> [char; 3] {
        self.facts.sign_chars
    }

    pub(crate) const fn minimum_grouping(&self) -> u8 {
        self.facts.minimum_grouping
    }
}

impl PartialEq for Locale {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
    }
}

impl Eq for Locale {}

impl fmt::Debug for Locale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Locale")
            .field("id", &self.id())
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// Sets a [`Locale`]'s facts directly: an app's own format, or a test's.
///
/// It edits raw facts and derives them as [`Locale::from_raw`] does, so a
/// built locale takes the same fallbacks.
#[derive(Clone, Debug)]
pub struct LocaleBuilder {
    raw: RawFacts,
    compact: Compact,
}

/// Where a locale's compact suffixes come from.
#[derive(Clone, Debug)]
enum Compact {
    /// [`COMPACT_REGIONS`]' English.
    ByRegion,
    /// These, or none.
    Set(Option<[String; 4]>),
}

impl LocaleBuilder {
    /// A builder that starts from `raw`.
    #[must_use]
    pub fn from_raw(raw: RawFacts) -> Self {
        Self {
            raw,
            compact: Compact::ByRegion,
        }
    }

    /// The identifier, language and region.
    #[must_use]
    pub fn id(mut self, id: &str, language: &str, region: &str) -> Self {
        id.clone_into(&mut self.raw.id);
        language.clone_into(&mut self.raw.language);
        region.clone_into(&mut self.raw.region);
        self
    }

    /// The numbers' decimal and grouping marks; a grouping of U+0000
    /// groups nothing, as [`Locale::grouping`] reports it.
    #[must_use]
    pub fn marks(mut self, decimal: char, grouping: char) -> Self {
        self.raw.decimal = decimal.to_string();
        self.raw.grouping = grouping_text(grouping);
        self
    }

    /// Money's decimal and grouping marks, as [`Self::marks`].
    #[must_use]
    pub fn money_marks(mut self, decimal: char, grouping: char) -> Self {
        self.raw.currency_decimal = decimal.to_string();
        self.raw.currency_grouping = grouping_text(grouping);
        self
    }

    /// A style's group sizes: next to the decimal mark, and further out (0
    /// for the same).
    #[must_use]
    pub fn grouping(mut self, style: NumberStyle, primary: u8, secondary: u8) -> Self {
        let facts = &mut self.raw.styles[style as usize];
        facts.grouping_size = primary;
        facts.secondary_grouping_size = secondary;
        self
    }

    /// The fewest digits in front of the first group for grouping to
    /// apply.
    #[must_use]
    pub const fn minimum_grouping(mut self, digits: u8) -> Self {
        self.raw.minimum_grouping_digits = digits;
        self
    }

    /// The digits: ten consecutive code points from `zero`.
    #[must_use]
    pub fn digits(mut self, zero: char) -> Self {
        let zero = u32::from(zero);
        self.raw.digits = std::array::from_fn(|d| {
            char::from_u32(zero + d as u32).map_or_else(String::new, String::from)
        });
        self
    }

    /// The minus and plus signs: the old minus in each style's negative
    /// affixes becomes `minus` (the plus forms follow from them). Affixes
    /// set afterwards are taken as given, and a style whose negative
    /// affixes hold no minus (accounting's parentheses) is unchanged.
    #[must_use]
    pub fn signs(mut self, minus: &str, plus: &str) -> Self {
        let old = std::mem::replace(&mut self.raw.minus, minus.to_owned());
        if !old.is_empty() {
            for style in &mut self.raw.styles {
                for affix in [&mut style.negative_prefix, &mut style.negative_suffix] {
                    if affix.contains(&old) {
                        *affix = affix.replacen(&old, minus, 1);
                    }
                }
            }
        }
        plus.clone_into(&mut self.raw.plus);
        self
    }

    /// A style's prefix and suffix, positive and negative; `¤` is where a
    /// money style's currency goes.
    #[must_use]
    pub fn affixes(mut self, style: NumberStyle, positive: [&str; 2], negative: [&str; 2]) -> Self {
        let facts = &mut self.raw.styles[style as usize];
        positive[0].clone_into(&mut facts.positive_prefix);
        positive[1].clone_into(&mut facts.positive_suffix);
        negative[0].clone_into(&mut facts.negative_prefix);
        negative[1].clone_into(&mut facts.negative_suffix);
        self
    }

    /// The locale's own currency.
    #[must_use]
    pub fn currency(mut self, code: Currency) -> Self {
        self.raw.currency = code.to_string();
        self
    }

    /// A currency of the table, its spacing bits set by hand: whether the
    /// symbol's first and last characters are symbols or separators.
    #[must_use]
    pub fn add_currency(
        mut self,
        code: Currency,
        symbol: &str,
        digits: u8,
        symbol_edges: [bool; 2],
    ) -> Self {
        let code = code.to_string();
        self.raw.currencies.retain(|c| c.code != code);
        self.raw.currencies.push(CurrencyFacts {
            code,
            symbol: symbol.to_owned(),
            name: String::new(),
            digits,
            common: true,
            symbol_edges,
        });
        self
    }

    /// The compact suffixes for thousands to trillions (`K M B T`), or
    /// none: the full grouped number. Unset, the region decides. A suffix
    /// longer than five bytes (the room a figure's suffix keeps past the
    /// style's own text) turns compact numbers off. Money writes them only
    /// where the longest also fits before every money suffix with its text
    /// and an ISO code ([`Locale::compact_money_suffixes`]).
    #[must_use]
    pub fn compact(mut self, suffixes: Option<[&str; 4]>) -> Self {
        self.compact = Compact::Set(suffixes.map(|s| s.map(str::to_owned)));
        self
    }

    /// The locale, and the fallbacks it took.
    #[must_use]
    pub fn build(self) -> (Locale, Fallbacks) {
        derive(&self.raw, Fallbacks::NONE, &self.compact)
    }
}

/// The regions whose English writes `K M B T` (L0b's check of Swift's
/// compact style on macOS 27.2; en_GB writes `k m bn tn`).
const COMPACT_REGIONS: [&str; 3] = ["US", "CA", "AU"];

/// [`Locale::ascii`]'s raw facts.
fn ascii_raw() -> RawFacts {
    let style = |prefix: &str, suffix: &str, minus: &str| StyleFacts {
        positive_prefix: prefix.to_owned(),
        positive_suffix: suffix.to_owned(),
        negative_prefix: format!("{minus}{prefix}"),
        negative_suffix: suffix.to_owned(),
        grouping_size: 3,
        ..StyleFacts::default()
    };
    RawFacts {
        id: "ascii".to_owned(),
        decimal: ".".to_owned(),
        grouping: ",".to_owned(),
        currency_decimal: ".".to_owned(),
        currency_grouping: ",".to_owned(),
        minimum_grouping_digits: 1,
        digits: std::array::from_fn(|d| d.to_string()),
        minus: "-".to_owned(),
        plus: "+".to_owned(),
        percent: "%".to_owned(),
        styles: [
            style("", "", "-"),
            style("", "%", "-"),
            style("¤ ", "", "-"),
            style("¤ ", "", "-"),
        ],
        currency: "XXX".to_owned(),
        patterns: (ASCII_PATTERNS.iter())
            .map(|&(key, pattern)| (key.to_owned(), pattern.to_owned()))
            .collect(),
        months: names(&MONTHS, usize::MAX),
        months_short: names(&MONTHS, 3),
        months_standalone: names(&MONTHS, usize::MAX),
        months_standalone_short: names(&MONTHS, 3),
        months_standalone_narrow: names(&MONTHS, 1),
        weekdays: names(&WEEKDAYS, usize::MAX),
        weekdays_short: names(&WEEKDAYS, 3),
        weekdays_narrow: names(&WEEKDAYS, 1),
        weekdays_standalone: names(&WEEKDAYS, usize::MAX),
        weekdays_standalone_short: names(&WEEKDAYS, 3),
        weekdays_standalone_narrow: names(&WEEKDAYS, 1),
        am: "AM".to_owned(),
        pm: "PM".to_owned(),
        eras: vec!["BC".to_owned(), "AD".to_owned()],
        eras_long: vec!["Before Christ".to_owned(), "Anno Domini".to_owned()],
        first_weekday: 2,
        min_days_in_first_week: 4,
        relative_named: (RELATIVE_NAMED.iter())
            .map(|&day| (day, english_day(day, true)))
            .collect(),
        relative_numeric: (RELATIVE_DAYS.iter())
            .map(|&day| (day, english_day(day, false)))
            .collect(),
        ..RawFacts::default()
    }
}

/// [`Locale::ascii`]'s dates: ISO 8601 for the numeric date, the 24-hour
/// clock, and English names in day-month-year order.
const ASCII_PATTERNS: [(&str, &str); 12] = [
    ("date.short", "yyyy-MM-dd"),
    ("date.medium", "d MMM y"),
    ("date.long", "d MMMM y"),
    ("date.full", "EEEE, d MMMM y"),
    ("tpl.MMMd", "d MMM"),
    ("tpl.yMMM", "MMM y"),
    ("tpl.y", "y"),
    ("tpl.EEE", "EEE"),
    ("tpl.EEEE", "EEEE"),
    ("time.short", "HH:mm"),
    ("time.medium", "HH:mm:ss"),
    ("datetime.medium", "d MMM y, HH:mm"),
];

/// The English months.
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The English weekdays, Sunday first.
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// Each name's first `letters` letters.
fn names(list: &[&str], letters: usize) -> Vec<String> {
    list.iter()
        .map(|n| n.chars().take(letters).collect())
        .collect()
}

/// `day` days from today in English, at the start of a sentence: by name
/// where English has one (`named`), else in numbers.
fn english_day(day: i8, named: bool) -> String {
    match (day, named) {
        (-1, true) => "Yesterday".to_owned(),
        (0, _) => "Today".to_owned(),
        (1, true) => "Tomorrow".to_owned(),
        (-1, false) => "1 day ago".to_owned(),
        (1, false) => "In 1 day".to_owned(),
        (..0, _) => format!("{} days ago", day.unsigned_abs()),
        _ => format!("In {day} days"),
    }
}

/// The derivation: raw facts to a locale.
fn derive(raw: &RawFacts, force: Fallbacks, compact: &Compact) -> (Locale, Fallbacks) {
    let mut taken = Fallbacks::NONE;
    let mut text = String::with_capacity(text_size(raw));
    // Past 64 KB a string is left out (empty). With the OS's facts only
    // currency names, pushed last, reach it; any other text left out gives
    // the ASCII locale (below).
    let refused = Cell::new(false);
    let mut push = |s: &str| {
        if text.len() + s.len() > TEXT_MAX {
            refused.set(true);
            return Span::default();
        }
        let span = Span::new(text.len(), s.len());
        text.push_str(s);
        span
    };
    let id = push(&raw.id);
    let language = push(&raw.language);
    let region = push(&raw.region);
    let (signs, sign_chars) = own_signs(raw, &mut push);

    // Digits: ten consecutive code points from a zero KUI writes. Derived
    // before dates so date-range recovery uses the exact digit system.
    let mut digits = digit_system(&raw.digits).unwrap_or_else(|| {
        taken |= Fallbacks::DIGITS;
        DigitSystem::LATIN
    });
    if force.contains(Fallbacks::DIGITS) {
        taken |= Fallbacks::DIGITS;
        digits = DigitSystem::LATIN;
    }

    // The dates' text comes before the styles' and the currencies': a
    // pattern's literals must sit in the first 64 KB.
    let (mut dates, date_fallbacks) = date::derive(
        raw,
        digits,
        taken.contains(Fallbacks::DIGITS),
        force,
        &mut push,
    );
    taken |= date_fallbacks;

    // Marks: each pair as body codes, the Arabic marks swapped in at write.
    let (marks, swapped, marks_fallback) = derive_marks(raw, force);
    if marks_fallback {
        taken |= Fallbacks::MARKS;
    }
    if swapped {
        digits = digits.with_arabic_marks();
    }

    // Styles, each to its fallback when its affixes do not derive.
    let mut styles = [Style::default(); 4];
    for style in NumberStyle::ALL {
        let money = matches!(style, NumberStyle::Currency | NumberStyle::Accounting);
        let facts = &raw.styles[style as usize];
        let derived = style_of(facts, money, &raw.minus, &raw.plus, &mut push);
        match derived {
            Some(s) if !force.contains(Fallbacks::style(style)) => styles[style as usize] = s,
            _ => {
                taken |= Fallbacks::style(style);
                styles[style as usize] = fallback_style(style, &styles, raw, &mut push);
            }
        }
    }
    if taken.contains(Fallbacks::DECIMAL) {
        // The decimal fallback writes ASCII digits, the locale's marks; a
        // locale has one digit system, so every style does.
        if digits.zero() != '0' {
            taken |= Fallbacks::DIGITS;
            if !raw.ranges.is_empty() {
                dates.drop_ranges();
                taken |= Fallbacks::RANGES;
            }
        }
        digits = if swapped {
            DigitSystem::LATIN.with_arabic_marks()
        } else {
            DigitSystem::LATIN
        };
    }

    let compact = compact_suffixes(raw, compact, &mut push);
    let compact_money = compact.is_some_and(|letters| money_has_room(&styles, letters));
    let (mut currencies, names) = currency_table(raw, &mut push);
    if refused.get() {
        return past_the_limit(raw, force);
    }
    for (entry, name) in currencies.iter_mut().zip(names) {
        entry.name = push(name);
    }
    let currency = Currency::parse(&raw.currency).unwrap_or(Currency::NONE);

    // The numbers' marks as written, after every fallback.
    let [decimal, grouping] = marks[0];
    text.shrink_to_fit();
    let facts = Facts {
        id,
        language,
        region,
        decimal: digits.char(decimal),
        grouping: if grouping == 0 {
            '\0'
        } else {
            digits.char(grouping)
        },
        marks,
        minimum_grouping: raw.minimum_grouping_digits.max(1),
        digits,
        figure_digits: figure::digit_byte(digits, &text),
        signs,
        sign_chars,
        styles,
        currency,
        own: own_index(&currencies, currency),
        currencies,
        compact,
        compact_money,
        dates,
        text,
    };
    let locale = Locale {
        epoch: EPOCH.fetch_add(1, Ordering::Relaxed),
        facts,
    };
    (locale, taken)
}

/// Derives number and currency decimal/grouping marks; returns the marks,
/// whether Arabic marks are swapped in at write time, and whether a fallback
/// was taken.
fn derive_marks(raw: &RawFacts, force: Fallbacks) -> ([[u8; 2]; 2], bool, bool) {
    let pairs = [
        (&raw.decimal, &raw.grouping),
        (&raw.currency_decimal, &raw.currency_grouping),
    ];
    let mut read: [Option<([u8; 2], bool)>; 2] = pairs.map(|(d, g)| mark_pair(d, g));
    let arabic = read.iter().flatten().any(|&(_, arabic)| arabic);
    for pair in &mut read {
        if let Some((codes, false)) = *pair
            && arabic
            && codes.iter().any(|c| matches!(c, b'.' | b','))
        {
            *pair = None;
        }
    }
    if force.contains(Fallbacks::MARKS) {
        read = [None, None];
    }
    let fallback = read.contains(&None);
    let (marks, swapped) = match read {
        [Some((numbers, a)), Some((money, b))] => ([numbers, money], a || b),
        [Some((codes, arabic)), None] | [None, Some((codes, arabic))] => ([codes, codes], arabic),
        [None, None] => ([[b'.', b','], [b'.', b',']], false),
    };
    (marks, swapped, fallback)
}

/// The locale of raw facts whose text, currency names aside, passes the
/// 64 KB a locale holds (raw facts an app makes; the OS's come nowhere
/// near): an empty sign or symbol would write a wrong amount, so it is
/// [`Locale::ascii`]'s, with every style and date form reported as fallen
/// back (and the digits and the marks, when they were others). Forced
/// fallbacks apply to the ASCII facts as to any.
fn past_the_limit(raw: &RawFacts, force: Fallbacks) -> (Locale, Fallbacks) {
    let (locale, taken) = derive(&ascii_raw(), force, &Compact::ByRegion);
    let mut taken = taken
        | Fallbacks::DECIMAL
        | Fallbacks::PERCENT
        | Fallbacks::CURRENCY
        | Fallbacks::ACCOUNTING
        | Fallbacks::DATES;
    if !raw.ranges.is_empty() {
        taken |= Fallbacks::RANGES;
    }
    if digit_system(&raw.digits).is_none_or(|d| d.zero() != '0') {
        taken |= Fallbacks::DIGITS;
    }
    let marks = [
        &raw.decimal,
        &raw.grouping,
        &raw.currency_decimal,
        &raw.currency_grouping,
    ];
    if marks != [".", ",", ".", ","] {
        taken |= Fallbacks::MARKS;
    }
    (locale, taken)
}

/// The text a derivation pushes, about: the currencies' texts are most of
/// it. Sized up front and shrunk to fit after, the arena is allocated once.
fn text_size(raw: &RawFacts) -> usize {
    raw.id.len()
        + raw.language.len()
        + raw.region.len()
        + raw.minus.len()
        + raw.plus.len()
        + raw.percent.len()
        + 3
        + (raw.currencies.iter())
            .map(|c| c.symbol.len() + c.name.len())
            .sum::<usize>()
        + 6 * 4 * AFFIX_TEXT_MAX
        + date_text_size(raw)
}

/// The compact suffixes (`K`, `M`, `B`, `T`) as `compact` sets them, placed
/// with `push`; none where a suffix is past the room beside the style's
/// text.
fn compact_suffixes(
    raw: &RawFacts,
    compact: &Compact,
    push: &mut impl FnMut(&str) -> Span,
) -> Option<[Span; 4]> {
    match compact {
        Compact::Set(Some(suffixes))
            if suffixes
                .iter()
                .any(|s| s.len() > AFFIX_MAX - AFFIX_TEXT_MAX) =>
        {
            None
        }
        Compact::Set(Some(suffixes)) => Some(suffixes.each_ref().map(|s| push(s))),
        Compact::Set(None) => None,
        Compact::ByRegion => (raw.language == "en"
            && COMPACT_REGIONS.contains(&raw.region.as_str()))
        .then(|| ["K", "M", "B", "T"].map(push)),
    }
}

/// Whether the longest of `letters` fits before every money suffix (the
/// currency and accounting styles' positive, negative and plus) with the
/// suffix's own text and, where the currency goes in it, an ISO code and
/// the U+00A0 beside it, the most a currency's place writes.
fn money_has_room(styles: &[Style; 4], letters: [Span; 4]) -> bool {
    let letter = letters
        .iter()
        .map(|s| usize::from(s.len))
        .max()
        .unwrap_or(0);
    [NumberStyle::Currency, NumberStyle::Accounting]
        .iter()
        .all(|&style| {
            let style = &styles[style as usize];
            [style.positive[1], style.negative[1], style.plus[1]]
                .iter()
                .all(|suffix| {
                    let currency = if suffix.slot.is_some() {
                        AFFIX_MAX - AFFIX_TEXT_MAX
                    } else {
                        0
                    };
                    letter + usize::from(suffix.text.len) + currency <= AFFIX_MAX
                })
        })
}

/// The dates' text, about: names, relative words and each pattern's
/// literals at most twice (a form's own and its fallback's).
fn date_text_size(raw: &RawFacts) -> usize {
    let lists = [
        &raw.months,
        &raw.months_short,
        &raw.months_standalone,
        &raw.months_standalone_short,
        &raw.months_standalone_narrow,
        &raw.weekdays,
        &raw.weekdays_short,
        &raw.weekdays_narrow,
        &raw.weekdays_standalone,
        &raw.weekdays_standalone_short,
        &raw.weekdays_standalone_narrow,
        &raw.eras,
        &raw.eras_long,
    ];
    let names: usize = lists.iter().flat_map(|l| l.iter()).map(String::len).sum();
    let relative: usize = (raw.relative_named.iter())
        .chain(&raw.relative_numeric)
        .map(|(_, t)| t.len())
        .sum();
    let patterns: usize = raw.patterns.iter().map(|(_, p)| p.len()).sum();
    let ranges: usize = raw
        .ranges
        .iter()
        .flat_map(|(_, outputs)| outputs.iter())
        .map(String::len)
        .sum();
    names + raw.am.len() + raw.pm.len() + relative + 2 * patterns + ranges
}

/// The minus, plus and percent signs as the locale writes them on their
/// own (the plain sign when the OS gave none), and each one's first
/// character that is no bidi mark (the plain sign's for a sign of bidi
/// marks only).
fn own_signs(raw: &RawFacts, push: &mut impl FnMut(&str) -> Span) -> ([Span; 3], [char; 3]) {
    let own = [(&raw.minus, '-'), (&raw.plus, '+'), (&raw.percent, '%')];
    let bidi = |c: &char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}');
    let sign_chars = own.map(|(sign, plain)| sign.chars().find(|c| !bidi(c)).unwrap_or(plain));
    let signs = own.map(|(sign, plain)| {
        if sign.is_empty() {
            push(plain.encode_utf8(&mut [0; 4]))
        } else {
            push(sign)
        }
    });
    (signs, sign_chars)
}

/// The locale's own currency's index in the sorted table; `u16::MAX` when
/// the table does not list it.
fn own_index(currencies: &[Entry], currency: Currency) -> u16 {
    currencies
        .binary_search_by_key(&currency, Entry::code)
        .ok()
        .and_then(|i| u16::try_from(i).ok())
        .unwrap_or(u16::MAX)
}

/// The currency table: each code KUI reads, sorted, once, at its size, with
/// its symbol placed; and the names, in the table's order, for the caller
/// to place last (the last text a locale places, so the names alone can
/// pass the 64 KB a span reaches).
fn currency_table<'r>(
    raw: &'r RawFacts,
    push: &mut impl FnMut(&str) -> Span,
) -> (Vec<Entry>, Vec<&'r str>) {
    let mut listed: Vec<(Currency, &CurrencyFacts)> = (raw.currencies.iter())
        .filter_map(|c| Some((Currency::parse(&c.code)?, c)))
        .collect();
    listed.sort_by_key(|&(code, _)| code);
    listed.dedup_by_key(|&mut (code, _)| code);
    let currencies: Vec<Entry> = (listed.iter())
        .map(|&(code, c)| {
            let mut entry = Entry::new(code, c.digits, c.common, c.symbol_edges);
            entry.symbol = push(&c.symbol);
            entry
        })
        .collect();
    let names = listed.iter().map(|(_, c)| c.name.as_str()).collect();
    (currencies, names)
}

/// The digit system of ten formatted digits, if they are consecutive from
/// a zero KUI writes.
fn digit_system(digits: &[String; 10]) -> Option<DigitSystem> {
    let mut chars = digits.iter().map(|d| {
        let mut c = d.chars();
        let first = c.next()?;
        c.next().is_none().then_some(first)
    });
    let zero = chars.next()??;
    let consecutive = chars
        .enumerate()
        .all(|(i, c)| c.map(u32::from) == Some(u32::from(zero) + i as u32 + 1));
    consecutive.then(|| DigitSystem::from_zero(zero)).flatten()
}

/// A decimal and a grouping mark as body codes, and whether they are the
/// Arabic marks; `None` when a body cannot hold them. An empty grouping
/// mark groups nothing (code 0).
fn mark_pair(decimal: &str, grouping: &str) -> Option<([u8; 2], bool)> {
    let one = |s: &str| -> Option<(u8, bool)> {
        let mut chars = s.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        match c {
            '\u{66b}' => Some((b'.', true)),
            '\u{66c}' => Some((b',', true)),
            // Signs are not marks.
            '-' | '+' | '%' | ':' | '(' | ')' | '/' | '\u{2212}' => None,
            _ => codes::of(c).map(|code| (code, false)),
        }
    };
    let (d, d_arabic) = one(decimal)?;
    let (g, g_arabic) = if grouping.is_empty() {
        (0, false)
    } else {
        one(grouping)?
    };
    // Under the Arabic swap a literal `.` or `,` beside an Arabic mark
    // would be swapped too.
    let arabic = d_arabic || g_arabic;
    let literal = |code: u8, swapped: bool| !swapped && matches!(code, b'.' | b',');
    if arabic && (literal(d, d_arabic) || literal(g, g_arabic)) {
        return None;
    }
    (d != g).then_some(([d, g], arabic))
}

/// A grouping mark as raw text: U+0000 is none.
fn grouping_text(grouping: char) -> String {
    if grouping == '\0' {
        String::new()
    } else {
        grouping.to_string()
    }
}

/// The largest affix text a style keeps: room for an ISO code and a
/// U+00A0 beside it, in money.
const AFFIX_TEXT_MAX: usize = AFFIX_MAX - 5;

/// A style's derived affixes and grouping; `None` when they do not derive:
/// an affix too long, a money style without its `¤` in both signs, a `¤`
/// where no currency goes, or negative affixes the same as the positive
/// ones (a negative number never loses its minus).
fn style_of(
    facts: &StyleFacts,
    money: bool,
    minus: &str,
    plus: &str,
    push: &mut impl FnMut(&str) -> Span,
) -> Option<Style> {
    let negative = [facts.negative_prefix.as_str(), &facts.negative_suffix];
    if negative == [facts.positive_prefix.as_str(), &facts.positive_suffix] {
        return None;
    }
    // A positive number shown with its sign: the minus in the negative
    // affixes made a plus, else the plus in front.
    let plus = if !minus.is_empty() && negative.iter().any(|t| t.contains(minus)) {
        negative.map(|t| t.replacen(minus, plus, 1))
    } else {
        [
            format!("{plus}{}", facts.positive_prefix),
            facts.positive_suffix.clone(),
        ]
    };
    let texts = [
        facts.positive_prefix.as_str(),
        &facts.positive_suffix,
        negative[0],
        negative[1],
        &plus[0],
        &plus[1],
    ];
    let mut split: [(String, Option<usize>); 6] = Default::default();
    for (part, text) in split.iter_mut().zip(texts) {
        *part = split_slot(text)?;
        if part.0.len() > AFFIX_TEXT_MAX || (part.1.is_some() && !money) {
            return None;
        }
    }
    let slots =
        |a: usize| usize::from(split[a].1.is_some()) + usize::from(split[a + 1].1.is_some());
    if money && (slots(0) != 1 || slots(2) != 1) {
        return None;
    }
    let mut affixes = [Affix::default(); 6];
    for (affix, (text, slot)) in affixes.iter_mut().zip(&split) {
        *affix = Affix {
            text: push(text),
            slot: slot.map(|at| at as u8),
        };
    }
    Some(Style {
        positive: [affixes[0], affixes[1]],
        negative: [affixes[2], affixes[3]],
        plus: [affixes[4], affixes[5]],
        primary: facts.grouping_size,
        secondary: facts.secondary_grouping_size,
        iso: false,
    })
}

/// An affix's text with its one `¤` taken out, and the `¤`'s byte index;
/// `None` for two.
fn split_slot(text: &str) -> Option<(String, Option<usize>)> {
    let mut parts = text.split('¤');
    let before = parts.next().unwrap_or_default();
    match (parts.next(), parts.next()) {
        (None, _) => Some((text.to_owned(), None)),
        (Some(after), None) => Some((format!("{before}{after}"), Some(before.len()))),
        _ => None,
    }
}

/// The longest sign a fallback style takes from the raw facts; a longer one
/// is the ASCII sign.
const SIGN_MAX: usize = 8;

/// A style's named fallback (§3.3 of the design note): accounting takes the
/// currency style; currency the decimal style's grouping with the ISO code
/// and U+00A0 in front, after the sign; percent the decimal style's
/// grouping with the percent sign after; decimal a plain minus with primary
/// grouping only. `done` holds the decimal style already (derived or its
/// fallback).
fn fallback_style(
    style: NumberStyle,
    done: &[Style; 4],
    raw: &RawFacts,
    push: &mut impl FnMut(&str) -> Span,
) -> Style {
    let or = |s: &'_ str, default: &'static str| {
        if s.is_empty() || s.len() > SIGN_MAX {
            default
        } else {
            s
        }
        .to_owned()
    };
    let (minus, plus) = (or(&raw.minus, "-"), or(&raw.plus, "+"));
    let decimal = &done[NumberStyle::Decimal as usize];
    let (primary, secondary) = match style {
        NumberStyle::Decimal => (raw.styles[NumberStyle::Decimal as usize].grouping_size, 0),
        _ => (decimal.primary, decimal.secondary),
    };
    let (before, after, money) = match style {
        NumberStyle::Decimal => (String::new(), String::new(), false),
        NumberStyle::Percent => (String::new(), or(&raw.percent, "%"), false),
        NumberStyle::Currency => ("\u{a0}".to_owned(), String::new(), true),
        NumberStyle::Accounting => return done[NumberStyle::Currency as usize],
    };
    // The currency's slot: after the sign, before the U+00A0.
    let slot = |sign: &str| money.then_some(sign.len() as u8);
    let mut affix = |text: &str, slot: Option<u8>| Affix {
        text: push(text),
        slot,
    };
    Style {
        positive: [affix(&before, slot("")), affix(&after, None)],
        negative: [
            affix(&format!("{minus}{before}"), slot(&minus)),
            affix(&after, None),
        ],
        plus: [
            affix(&format!("{plus}{before}"), slot(&plus)),
            affix(&after, None),
        ],
        primary,
        secondary,
        iso: money,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §6.1's memory row: four bytes a span, twelve a currency.
    #[test]
    fn a_span_is_4_bytes_and_an_entry_12() {
        assert_eq!((size_of::<Span>(), size_of::<Entry>()), (4, 12));
        let entry = Entry::new(Currency::code(*b"KWD"), 3, true, [false, true]);
        let read = (entry.code(), entry.digits(), entry.common(), entry.edges());
        assert_eq!(read, (Currency::code(*b"KWD"), 3, true, [false, true]));
        let entry = Entry::new(Currency::code(*b"ZZZ"), 99, false, [true, false]);
        let read = (entry.code(), entry.digits(), entry.common(), entry.edges());
        assert_eq!(
            read,
            (Currency::code(*b"ZZZ"), MAX_SCALE, false, [true, false])
        );
    }

    /// The 64 KB of text a locale keeps: every shipped fixture is within
    /// it, so nothing is left out (past it, the currency names would be).
    #[cfg(feature = "testing")]
    #[test]
    fn every_fixture_keeps_its_text_whole() {
        for id in crate::testing::FIXTURE_IDS {
            let raw = crate::testing::fixture(id).raw;
            let locale = Locale::from_raw(&raw).0;
            println!("{id}: {} bytes of text", locale.facts.text.len());
            let mut seen = Vec::new();
            for c in &raw.currencies {
                let Some(code) = Currency::parse(&c.code) else {
                    continue;
                };
                if seen.contains(&code) {
                    continue;
                }
                seen.push(code);
                let info = locale.currency_info(code);
                let read = info.map(|i| (i.symbol, i.name));
                assert_eq!(read, Some((&*c.symbol, &*c.name)), "{id} {code}");
            }
            assert!(!seen.is_empty(), "{id}: no currencies");
            assert!(locale.facts.text.len() <= TEXT_MAX, "{id}");
        }
    }
}
