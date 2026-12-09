//! CNC Trough feel, Ceramic Field daylight scheme, and dual-row dark/light
//! accent palettes for KUI (ADR-055, WT2, `w-design.md` 2026-11-25 theme-crate
//! split).
//!
//! Built solely on `kui-widgets`'s public theme and feel APIs, with zero
//! private access and zero normal dependency on `kui-theme-rubber`. Each
//! exported part ([`CERAMIC_FIELD`], [`MACHINED_DARK`], [`PERSIMMON`],
//! [`GLACIER`], [`PLUM`], [`CLOUD`], [`CYAN`], and [`TROUGH`]) can be mixed
//! freely with any other theme crate's schemes, palettes, or feels, or
//! installed together via [`THEME_LIGHT`] or [`THEME_DARK`].

#![forbid(unsafe_code)]

mod dashboard;
mod kernel;
mod scheme;
mod widgets;

pub use scheme::{CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PERSIMMON, PLUM, accent_row};

use kui_widgets::feel::{FINISHES, ScrollMetrics};
use kui_widgets::{Feel, Theme};

use crate::dashboard::{
    TROUGH_ACTION_BAY, TROUGH_ACTION_PAD, TROUGH_ACTION_PAD_NEG, TROUGH_ACTION_PAD_POS,
    TROUGH_ACTION_PAD_WARN, TROUGH_CENTER_CELL, TROUGH_HALF_ROW,
};
use crate::kernel::{
    TROUGH_BAY, TROUGH_DECK, TROUGH_FIELD_RING, TROUGH_FLOAT, TROUGH_FOCUS_RING, TROUGH_KEY,
    TROUGH_NEGATIVE, TROUGH_POSITIVE, TROUGH_PRIMARY, TROUGH_RAISED,
};
use crate::widgets::keys::{TROUGH_HINT, TROUGH_MICRO_KEY, TROUGH_STRIP_KEY};
use crate::widgets::rows::{
    TROUGH_MARK_PIVOT, TROUGH_MARK_STALE, TROUGH_MARK_TINT, TROUGH_ROW, TROUGH_TABLE_HEAD,
};
use crate::widgets::segments::{
    TROUGH_GROUP_SEG, TROUGH_GROUP_SEG_NEG, TROUGH_GROUP_SEG_POS, TROUGH_GROUP_SEG_WARN,
    TROUGH_SEG_GROUP, TROUGH_SEG_GROUP_IN_ROW, TROUGH_SEGMENT_RING, TROUGH_STRIP, TROUGH_STRIP_SEG,
    TROUGH_STRIP_SEG_NEG, TROUGH_STRIP_SEG_POS, TROUGH_STRIP_SEG_WARN,
};
use crate::widgets::status::{
    TROUGH_CHIP, TROUGH_CHIP_NEG, TROUGH_CHIP_POS, TROUGH_CHIP_PRIMARY, TROUGH_CHIP_WARN,
    TROUGH_LED, TROUGH_LED_NEG, TROUGH_LED_POS, TROUGH_LED_PRIMARY, TROUGH_LED_WARN,
    TROUGH_READOUT, TROUGH_READOUT_NEG, TROUGH_READOUT_POS,
};

/// CNC Trough's machined slim scrollbar metrics: 5 pt groove/thumb inset 2 pt
/// from the port edge with a 28 pt minimum thumb length.
pub const TROUGH_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 5.0,
    inset: 2.0,
    min_thumb: 28.0,
};

/// CNC Trough, the machined titanium / ceramic material feel.
///
/// Uses bordered Positive/Negative finishes, crisp 10 pt corners, centered
/// vertical drops, flush field rings, and 1 pt sigma-0 specular catch-lines.
pub static TROUGH: Feel = Feel::new(
    "CNC Trough",
    [
        [
            &TROUGH_KEY,
            &TROUGH_PRIMARY,
            &TROUGH_POSITIVE,
            &TROUGH_NEGATIVE,
            &TROUGH_KEY,
        ],
        [&TROUGH_FOCUS_RING; FINISHES],
        [&TROUGH_FIELD_RING; FINISHES],
        [&TROUGH_DECK; FINISHES],
        [&TROUGH_BAY; FINISHES],
        [&TROUGH_RAISED; FINISHES],
        [&TROUGH_FLOAT; FINISHES],
        [&TROUGH_ROW; FINISHES],
        [&TROUGH_HALF_ROW; FINISHES],
        [&TROUGH_CENTER_CELL; FINISHES],
        [
            &TROUGH_MARK_TINT,
            &TROUGH_MARK_PIVOT,
            &TROUGH_MARK_TINT,
            &TROUGH_MARK_TINT,
            &TROUGH_MARK_STALE,
        ],
        [&TROUGH_TABLE_HEAD; FINISHES],
        [&TROUGH_MICRO_KEY; FINISHES],
        [&TROUGH_SEG_GROUP_IN_ROW; FINISHES],
        [&TROUGH_SEG_GROUP; FINISHES],
        [
            &TROUGH_GROUP_SEG,
            &TROUGH_GROUP_SEG,
            &TROUGH_GROUP_SEG_POS,
            &TROUGH_GROUP_SEG_NEG,
            &TROUGH_GROUP_SEG_WARN,
        ],
        [&TROUGH_SEGMENT_RING; FINISHES],
        [&TROUGH_HINT; FINISHES],
        [&TROUGH_STRIP; FINISHES],
        [
            &TROUGH_STRIP_SEG,
            &TROUGH_STRIP_SEG,
            &TROUGH_STRIP_SEG_POS,
            &TROUGH_STRIP_SEG_NEG,
            &TROUGH_STRIP_SEG_WARN,
        ],
        [&TROUGH_STRIP_KEY; FINISHES],
        [&TROUGH_ACTION_BAY; FINISHES],
        [
            &TROUGH_ACTION_PAD,
            &TROUGH_ACTION_PAD,
            &TROUGH_ACTION_PAD_POS,
            &TROUGH_ACTION_PAD_NEG,
            &TROUGH_ACTION_PAD_WARN,
        ],
        [
            &TROUGH_CHIP,
            &TROUGH_CHIP_PRIMARY,
            &TROUGH_CHIP_POS,
            &TROUGH_CHIP_NEG,
            &TROUGH_CHIP_WARN,
        ],
        [
            &TROUGH_LED,
            &TROUGH_LED_PRIMARY,
            &TROUGH_LED_POS,
            &TROUGH_LED_NEG,
            &TROUGH_LED_WARN,
        ],
        [
            &TROUGH_READOUT,
            &TROUGH_READOUT,
            &TROUGH_READOUT_POS,
            &TROUGH_READOUT_NEG,
            &TROUGH_READOUT,
        ],
    ],
    TROUGH_SCROLL_METRICS,
);

/// Compile-time budget check: CNC Trough stays within `kui-widgets`'s part caps.
const _: () = assert!(TROUGH.fits(), "TROUGH stays within its parts' caps");

/// Compile-time idle proof: CNC Trough declares no ambient effects (§5 #2, §7.3 #4).
const _: () = assert!(TROUGH.idles(), "TROUGH idles at rest");

/// Daylight CNC Trough bundle: [`CERAMIC_FIELD`] light chrome, [`PERSIMMON`]
/// accent (automatically selecting its light row), and [`TROUGH`] feel.
pub const THEME_LIGHT: Theme = Theme::new(CERAMIC_FIELD, PERSIMMON, &TROUGH);

/// Dark CNC Trough bundle: [`MACHINED_DARK`] dark chrome, [`GLACIER`] accent
/// (automatically selecting its dark row), and [`TROUGH`] feel.
pub const THEME_DARK: Theme = Theme::new(MACHINED_DARK, GLACIER, &TROUGH);
