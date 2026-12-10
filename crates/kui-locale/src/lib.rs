//! KUI's numbers in the user's locale.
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
//! compact axis value) and writes it into a [`Figure`] with no allocation:
//! a body of one-byte codes the numeric fast path draws, a prefix and a
//! suffix, rounded exactly (half-even unless told otherwise) on integers.
//!
//! **std only.** The crate depends on nothing, KUI's or another's, and has
//! no platform code, so everything here runs and is tested on any platform.
//! kui-core's dependency gate (`tests/dependency_gate.rs`) holds it to that.

mod facts;
mod figure;
mod fixed;
mod fmt;
mod raw;
pub mod samples;
#[cfg(feature = "testing")]
pub mod testing;

pub use facts::{Currency, CurrencyInfo, Fallbacks, Locale, LocaleBuilder};
pub use figure::{AFFIX_MAX, BODY_MAX, DigitSystem, Figure, UTF8_MAX, codes};
pub use fixed::{Fixed, MAX_SCALE};
pub use fmt::{CurrencyDisplay, Fmt, Round, Sign};
pub use raw::{CurrencyFacts, NumberStyle, RawFacts, StyleFacts};
