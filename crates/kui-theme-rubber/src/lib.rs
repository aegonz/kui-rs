//! Soft Rubber feel, Dark Titanium scheme, and Persimmon palette for KUI
//! (ADR-055, `w-design.md` 2026-11-25 theme-crate split).
//!
//! Built solely on `kui-widgets`'s public theme and feel APIs, with zero
//! private access. Each part ([`DARK_TITANIUM`], [`PERSIMMON`], [`RUBBER`])
//! can be mixed freely with any other theme crate's schemes, palettes, or
//! feels, or installed together via [`THEME`].

#![forbid(unsafe_code)]

mod dashboard;
mod kernel;
mod scheme;
mod widgets;

pub use scheme::{DARK_TITANIUM, PERSIMMON, accent_row};

use kui_widgets::feel::{FINISHES, ScrollMetrics};
use kui_widgets::{Feel, Theme};

use crate::dashboard::{
    RUBBER_ACTION_BAY, RUBBER_ACTION_PAD, RUBBER_ACTION_PAD_NEG, RUBBER_ACTION_PAD_POS,
    RUBBER_ACTION_PAD_WARN, RUBBER_CENTER_CELL, RUBBER_HALF_ROW,
};
use crate::kernel::{
    FIELD_RING, FOCUS_RING, RUBBER_BAY, RUBBER_DECK, RUBBER_DOME, RUBBER_FLOAT, RUBBER_KEY,
    RUBBER_NEGATIVE, RUBBER_POSITIVE, RUBBER_RAISED,
};
use crate::widgets::keys::{RUBBER_HINT, RUBBER_MICRO_KEY, RUBBER_STRIP_KEY};
use crate::widgets::rows::{
    RUBBER_MARK_PIVOT, RUBBER_MARK_STALE, RUBBER_MARK_TINT, RUBBER_ROW, RUBBER_TABLE_HEAD,
};
use crate::widgets::segments::{
    RUBBER_GROUP_SEG, RUBBER_GROUP_SEG_NEG, RUBBER_GROUP_SEG_POS, RUBBER_GROUP_SEG_WARN,
    RUBBER_SEG_GROUP, RUBBER_SEG_GROUP_IN_ROW, RUBBER_SEGMENT_RING, RUBBER_STRIP, RUBBER_STRIP_SEG,
    RUBBER_STRIP_SEG_NEG, RUBBER_STRIP_SEG_POS, RUBBER_STRIP_SEG_WARN,
};
use crate::widgets::status::{
    RUBBER_CHIP, RUBBER_CHIP_NEG, RUBBER_CHIP_POS, RUBBER_CHIP_PRIMARY, RUBBER_CHIP_WARN,
    RUBBER_LED, RUBBER_LED_NEG, RUBBER_LED_POS, RUBBER_LED_PRIMARY, RUBBER_LED_WARN,
    RUBBER_READOUT, RUBBER_READOUT_NEG, RUBBER_READOUT_POS,
};

/// Soft Rubber's default scrollbar metrics: 6 pt pill track/thumb inset 2 pt
/// from the port edge with a 24 pt minimum thumb length.
pub const RUBBER_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Soft Rubber, the tactile material feel, including pillowed borderless
/// Positive (Smoked Emerald), Negative (Smoked Crimson), and Warning (Smoked
/// Amber) finishes.
pub static RUBBER: Feel = Feel::new(
    "Soft Rubber",
    [
        [
            &RUBBER_KEY,
            &RUBBER_DOME,
            &RUBBER_POSITIVE,
            &RUBBER_NEGATIVE,
            &RUBBER_KEY,
        ],
        [&FOCUS_RING; FINISHES],
        [&FIELD_RING; FINISHES],
        [&RUBBER_DECK; FINISHES],
        [&RUBBER_BAY; FINISHES],
        [&RUBBER_RAISED; FINISHES],
        [&RUBBER_FLOAT; FINISHES],
        [&RUBBER_ROW; FINISHES],
        [&RUBBER_HALF_ROW; FINISHES],
        [&RUBBER_CENTER_CELL; FINISHES],
        [
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_PIVOT,
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_STALE,
        ],
        [&RUBBER_TABLE_HEAD; FINISHES],
        [&RUBBER_MICRO_KEY; FINISHES],
        [&RUBBER_SEG_GROUP_IN_ROW; FINISHES],
        [&RUBBER_SEG_GROUP; FINISHES],
        [
            &RUBBER_GROUP_SEG,
            &RUBBER_GROUP_SEG,
            &RUBBER_GROUP_SEG_POS,
            &RUBBER_GROUP_SEG_NEG,
            &RUBBER_GROUP_SEG_WARN,
        ],
        [&RUBBER_SEGMENT_RING; FINISHES],
        [&RUBBER_HINT; FINISHES],
        [&RUBBER_STRIP; FINISHES],
        [
            &RUBBER_STRIP_SEG,
            &RUBBER_STRIP_SEG,
            &RUBBER_STRIP_SEG_POS,
            &RUBBER_STRIP_SEG_NEG,
            &RUBBER_STRIP_SEG_WARN,
        ],
        [&RUBBER_STRIP_KEY; FINISHES],
        [&RUBBER_ACTION_BAY; FINISHES],
        [
            &RUBBER_ACTION_PAD,
            &RUBBER_ACTION_PAD,
            &RUBBER_ACTION_PAD_POS,
            &RUBBER_ACTION_PAD_NEG,
            &RUBBER_ACTION_PAD_WARN,
        ],
        [
            &RUBBER_CHIP,
            &RUBBER_CHIP_PRIMARY,
            &RUBBER_CHIP_POS,
            &RUBBER_CHIP_NEG,
            &RUBBER_CHIP_WARN,
        ],
        [
            &RUBBER_LED,
            &RUBBER_LED_PRIMARY,
            &RUBBER_LED_POS,
            &RUBBER_LED_NEG,
            &RUBBER_LED_WARN,
        ],
        [
            &RUBBER_READOUT,
            &RUBBER_READOUT,
            &RUBBER_READOUT_POS,
            &RUBBER_READOUT_NEG,
            &RUBBER_READOUT,
        ],
    ],
    RUBBER_SCROLL_METRICS,
);

/// Compile-time budget check: Soft Rubber stays within `kui-widgets`'s part caps.
const _: () = assert!(RUBBER.fits(), "RUBBER stays within its parts' caps");

/// Compile-time idle proof: Soft Rubber declares no ambient effects (§5 #2, §7.3 #4).
const _: () = assert!(RUBBER.idles(), "RUBBER idles at rest");

/// Complete Soft Rubber bundle: [`DARK_TITANIUM`] chrome, [`PERSIMMON`] accent,
/// and [`RUBBER`] feel.
pub const THEME: Theme = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);
