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

mod glyphs;
mod kernel;
mod panels;
mod scheme;
mod widgets;

pub use glyphs::TROUGH_GLYPHS;
pub use panels::PANELS;
pub use scheme::{CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PERSIMMON, PLUM, accent_row};

use kui_widgets::feel::{Curve, Kernel, PartRow, PopupMetrics, PopupMotion, ScrollMetrics};
use kui_widgets::{Feel, Finish, Part, Theme};

use crate::kernel::{
    TROUGH_BAY, TROUGH_DECK, TROUGH_FIELD_RING, TROUGH_FLOAT, TROUGH_FOCUS_RING, TROUGH_KEY,
    TROUGH_NEGATIVE, TROUGH_POSITIVE, TROUGH_PRIMARY, TROUGH_RAISED,
};
use crate::widgets::controls::{
    TROUGH_CHECK, TROUGH_CHECK_PRIMARY, TROUGH_FILL, TROUGH_FILL_NEG, TROUGH_FILL_POS,
    TROUGH_FILL_PRIMARY, TROUGH_FILL_WARN, TROUGH_RADIO, TROUGH_RADIO_PRIMARY, TROUGH_THUMB,
    TROUGH_TRACK,
};
use crate::widgets::keys::{TROUGH_HINT, TROUGH_MICRO_KEY, TROUGH_STRIP_KEY};
use crate::widgets::popups::{TROUGH_MENU_ITEM, TROUGH_POPOVER, TROUGH_TOOLTIP};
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
    TROUGH_LED, TROUGH_LED_NEG, TROUGH_LED_POS, TROUGH_LED_PRIMARY, TROUGH_LED_WARN, TROUGH_NOTICE,
    TROUGH_NOTICE_NEG, TROUGH_NOTICE_POS, TROUGH_NOTICE_PRIMARY, TROUGH_NOTICE_WARN,
    TROUGH_READOUT, TROUGH_READOUT_NEG, TROUGH_READOUT_POS, TROUGH_SKELETON,
};

/// CNC Trough's machined slim scrollbar metrics: 5 pt groove/thumb inset 2 pt
/// from the port edge with a 28 pt minimum thumb length.
pub const TROUGH_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 5.0,
    inset: 2.0,
    min_thumb: 28.0,
};

/// CNC Trough's pop-up metrics: a 100 ms ease-out scale in from 97 %, a
/// 60 ms fade out, 8 pt from the window's edge at least, and a 30 % dim behind a
/// modal.
pub const TROUGH_POPUP_METRICS: PopupMetrics = PopupMetrics {
    enter: PopupMotion {
        ms: 100,
        curve: Curve::EaseOut.to_core(),
        scale: 0.97,
        slide: 0.0,
        fade: false,
    },
    exit: PopupMotion {
        ms: 60,
        curve: Curve::Linear.to_core(),
        scale: 1.0,
        slide: 0.0,
        fade: true,
    },
    margin: 8.0,
    dim: 0.3,
};

/// CNC Trough, the machined titanium / ceramic material feel.
///
/// Uses bordered Positive/Negative finishes, crisp 10 pt corners, centered
/// vertical drops, flush field rings, and 1 pt sigma-0 specular catch-lines.
pub static TROUGH: Feel = Feel::new(
    "CNC Trough",
    Kernel {
        key: PartRow::of([
            &TROUGH_KEY,
            &TROUGH_PRIMARY,
            &TROUGH_POSITIVE,
            &TROUGH_NEGATIVE,
            &TROUGH_KEY,
        ]),
        focus_ring: PartRow::all(&TROUGH_FOCUS_RING),
        field_ring: PartRow::all(&TROUGH_FIELD_RING),
        base: PartRow::all(&TROUGH_DECK),
        sunken: PartRow::all(&TROUGH_BAY),
        raised: PartRow::all(&TROUGH_RAISED),
        float: PartRow::all(&TROUGH_FLOAT),
    },
    TROUGH_SCROLL_METRICS,
)
.popup(TROUGH_POPUP_METRICS)
.with_glyphs(&TROUGH_GLYPHS)
.part(Part::ROW, &TROUGH_ROW)
.row(
    Part::ROW_MARK,
    PartRow::of([
        &TROUGH_MARK_TINT,
        &TROUGH_MARK_PIVOT,
        &TROUGH_MARK_TINT,
        &TROUGH_MARK_TINT,
        &TROUGH_MARK_STALE,
    ]),
)
.part(Part::TABLE_HEAD, &TROUGH_TABLE_HEAD)
.part(Part::MENU_ITEM, &TROUGH_MENU_ITEM)
.part(Part::POPOVER, &TROUGH_POPOVER)
.part(Part::TOOLTIP, &TROUGH_TOOLTIP)
.part(Part::MICRO_KEY, &TROUGH_MICRO_KEY)
.part(Part::SEGMENT_GROUP_IN_ROW, &TROUGH_SEG_GROUP_IN_ROW)
.part(Part::SEGMENT_GROUP, &TROUGH_SEG_GROUP)
.row(
    Part::GROUP_SEGMENT,
    PartRow::of([
        &TROUGH_GROUP_SEG,
        &TROUGH_GROUP_SEG,
        &TROUGH_GROUP_SEG_POS,
        &TROUGH_GROUP_SEG_NEG,
        &TROUGH_GROUP_SEG_WARN,
    ]),
)
.part(Part::SEGMENT_RING, &TROUGH_SEGMENT_RING)
.part(Part::HINT, &TROUGH_HINT)
.part(Part::STRIP, &TROUGH_STRIP)
.row(
    Part::STRIP_SEGMENT,
    PartRow::of([
        &TROUGH_STRIP_SEG,
        &TROUGH_STRIP_SEG,
        &TROUGH_STRIP_SEG_POS,
        &TROUGH_STRIP_SEG_NEG,
        &TROUGH_STRIP_SEG_WARN,
    ]),
)
.part(Part::STRIP_KEY, &TROUGH_STRIP_KEY)
.row(
    Part::CHIP,
    PartRow::of([
        &TROUGH_CHIP,
        &TROUGH_CHIP_PRIMARY,
        &TROUGH_CHIP_POS,
        &TROUGH_CHIP_NEG,
        &TROUGH_CHIP_WARN,
    ]),
)
.row(
    Part::LED,
    PartRow::of([
        &TROUGH_LED,
        &TROUGH_LED_PRIMARY,
        &TROUGH_LED_POS,
        &TROUGH_LED_NEG,
        &TROUGH_LED_WARN,
    ]),
)
.row(
    Part::READOUT,
    PartRow::of([
        &TROUGH_READOUT,
        &TROUGH_READOUT,
        &TROUGH_READOUT_POS,
        &TROUGH_READOUT_NEG,
        &TROUGH_READOUT,
    ]),
)
.row(
    Part::NOTICE,
    PartRow::of([
        &TROUGH_NOTICE,
        &TROUGH_NOTICE_PRIMARY,
        &TROUGH_NOTICE_POS,
        &TROUGH_NOTICE_NEG,
        &TROUGH_NOTICE_WARN,
    ]),
)
.part(Part::SKELETON, &TROUGH_SKELETON)
.part(Part::CHECK, &TROUGH_CHECK)
.with(Part::CHECK, Finish::Primary, &TROUGH_CHECK_PRIMARY)
.part(Part::TRACK, &TROUGH_TRACK)
.row(
    Part::FILL,
    PartRow::of([
        &TROUGH_FILL,
        &TROUGH_FILL_PRIMARY,
        &TROUGH_FILL_POS,
        &TROUGH_FILL_NEG,
        &TROUGH_FILL_WARN,
    ]),
)
.part(Part::THUMB, &TROUGH_THUMB)
.part(Part::RADIO, &TROUGH_RADIO)
.with(Part::RADIO, Finish::Primary, &TROUGH_RADIO_PRIMARY)
.with_catalog(&PANELS);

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
