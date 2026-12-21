//! KUI's numbers and dates in the user's locale.
//!
//! [`Fixed`] is the one exact decimal for every amount in KUI: an `i64` and
//! a count of decimals, with no `f64` on the way. It lives here, below the
//! core, so code that formats and parses numbers for a locale works on it
//! without depending on the core. kui-core re-exports it and [`MAX_SCALE`]
//! from its `numeric` module, so every path that named them there still
//! does, and keeps its own zero-allocation formatting of it (`Num::scaled`)
//! and its tick schedules (`Steps`).
//!
//! [`RawFacts`] are a locale's facts as the OS gives them (separators,
//! affixes and patterns as text, names, words), before anything is derived
//! from them: the seam each platform fills (kui-host on macOS). The
//! [`samples`] are the values the OS formats for a capture's goldens; the
//! `testing` feature's `testing` module holds the captured fixtures, so
//! what is derived from raw facts is checked against the OS's own output
//! on any platform.
//!
//! A [`Locale`] is derived from raw facts ([`Locale::from_raw`]) or set
//! field by field ([`Locale::builder`]); [`Locale::ascii`] is the one a
//! window starts with. [`Fmt`] describes a formatted number (a plain
//! number, money in the currency's decimals, accounting, a percentage, a
//! compact axis value or amount) and writes it into a [`Figure`] with no
//! allocation: a body of one-byte codes the numeric fast path draws, a
//! prefix and a suffix, rounded exactly (half-even unless told otherwise)
//! on integers.
//!
//! [`parse_number`] reads a typed or pasted number back into a [`Fixed`]
//! (`1.234,56 €` under German facts is 1234.56 euros), [`check_partial`]
//! answers mid-entry, and [`detect_marks`] picks an imported column's
//! marks: plain functions, with no allocation.
//!
//! [`date`] writes a [`CivilDateTime`] in one of the locale's
//! [`DateForm`]s into [`DateText`], and [`date_figure`] the digit forms
//! (a numeric date, a time) into a [`Figure`] for the numeric fast path;
//! [`date_parts`] gives any form's numbers, names and text in the locale's
//! order, for a caller that draws each piece (each name list shaped once);
//! [`relative_day`] names a day from today (`Yesterday`, `In 3 days`);
//! [`date_range`] formats a date interval (`Mar 2 – 9, 2026`, `2.–9. März 2026`).
//! The patterns are the OS's, compiled once when the locale is made.
//! [`parse_date`] reads a date back (`9.12.2026`, `Dec 9, 2026`, ISO
//! 8601), in time linear in the text's length, and [`detect_order`] picks
//! an imported column's order.
//!
//! **64 KB of text a locale.** A locale keeps its text (names, symbols,
//! affixes, patterns, words) in one string that four-byte spans reach, so
//! at most its first 64 KB. The currency names go in last: any past that
//! are left empty ([`CurrencyInfo::name`]), while the symbols, the codes
//! and every other text stay whole. Raw facts an app makes whose other
//! text passes the limit give [`Locale::ascii`]'s locale, every style and
//! date form reported as fallen back ([`Fallbacks`]), and the digits and
//! the marks when they were others. None of the
//! checked-in fixtures comes near it: th_TH, the largest, keeps about
//! 16 KB, a quarter of it.
//!
//! [`fold`] searches and sorts text whatever its case, accents and width,
//! as macOS's own search folds it, with no allocation: a query folded once
//! into a [`fold::Needle`] and found in a text in one pass, two texts
//! compared folded ([`fold::eq`], [`fold::cmp`]).
//!
//! [`LocaleFacts`] is what a window formats with, as one value: the locale,
//! today and the time zone's change count, numbered so that a window
//! applies only the newest. The host reads it; the core's window applies
//! it, so it lives here, below both.
//!
//! **Which locale an app gets.** The platform picks the current locale,
//! and on macOS it depends on how the program runs. The OS gives an app
//! the user's region with a language the app has: a KUI app's bundle
//! declares English (kui-bundle writes `CFBundleDevelopmentRegion` `en`
//! unless the app names its own language), so a German user gets
//! `en_DE`, English words with German separators, date order and
//! currency, as a native app shows them. A program run without a bundle
//! (`cargo run`) declares no language and gets the user's own, `de_DE`:
//! its numbers usually look the same, but month and day names are in the
//! user's language, so bundle it to see what a user sees.
//!
//! **std only.** The crate depends on nothing, KUI's or another's, and has
//! no platform code, so everything here runs and is tested on any platform.
//! kui-core's dependency gate (`tests/dependency_gate.rs`) holds it to that.

mod date;
mod facts;
mod figure;
mod fixed;
mod fmt;
pub mod fold;
mod live;
mod parse;
mod raw;
pub mod samples;
#[cfg(feature = "testing")]
pub mod testing;

pub use date::{
    CivilDate, CivilDateTime, DATE_PARTS_MAX, DATE_TEXT_MAX, DATE_TOKENS_MAX, DATE_WORD_MAX,
    DateError, DateForm, DateNameKind, DateNames, DateOrder, DateParse, DatePart, DateParts,
    DateText, MAX_YEAR, ParsedDate, Weekday, date, date_figure, date_parts, date_range,
    detect_order, parse_date, relative_day,
};
pub use facts::{Currency, CurrencyInfo, Fallbacks, Locale, LocaleBuilder};
pub use figure::{AFFIX_MAX, BODY_MAX, DigitSystem, Figure, UTF8_MAX, codes};
pub use fixed::{Fixed, MAX_SCALE};
pub use fmt::{CurrencyDisplay, Fmt, Round, Sign};
pub use live::{LocaleChange, LocaleFacts};
pub use parse::{
    FieldKind, Marks, NumberParse, Parse, ParseError, Parsed, Partial, check_partial, detect_marks,
    is_number_key, parse_number,
};
pub use raw::{CurrencyFacts, NumberStyle, RawFacts, StyleFacts};
