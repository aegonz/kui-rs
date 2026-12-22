//! Soft Rubber feel, Dark Titanium scheme, and Persimmon palette for KUI
//! (ADR-055, `w-design.md` 2026-11-25 theme-crate split).
//!
//! Built solely on `kui-widgets`'s public theme and feel APIs, with zero
//! private access. Each part ([`DARK_TITANIUM`], [`PERSIMMON`], [`RUBBER`])
//! can be mixed freely with any other theme crate's schemes, palettes, or
//! feels, or installed together via [`THEME`].

#![forbid(unsafe_code)]

mod glyphs;
mod kernel;
mod panels;
mod scheme;
mod widgets;

pub use glyphs::RUBBER_GLYPHS;
pub use panels::PANELS;
pub use scheme::{DARK_TITANIUM, PERSIMMON, accent_row};

use kui_widgets::feel::{Curve, Kernel, PartRow, PopupMetrics, PopupMotion, ScrollMetrics};
use kui_widgets::{Feel, Finish, Part, Theme};

use crate::kernel::{
    FIELD_RING, FOCUS_RING, RUBBER_BAY, RUBBER_DECK, RUBBER_DOME, RUBBER_FLOAT, RUBBER_KEY,
    RUBBER_NEGATIVE, RUBBER_POSITIVE, RUBBER_RAISED,
};
use crate::widgets::controls::{
    RUBBER_CHECK, RUBBER_CHECK_PRIMARY, RUBBER_FILL, RUBBER_FILL_NEG, RUBBER_FILL_POS,
    RUBBER_FILL_PRIMARY, RUBBER_FILL_WARN, RUBBER_RADIO, RUBBER_RADIO_PRIMARY, RUBBER_THUMB,
    RUBBER_TRACK,
};
use crate::widgets::keys::{RUBBER_HINT, RUBBER_MICRO_KEY, RUBBER_STRIP_KEY};
use crate::widgets::popups::{RUBBER_MENU_ITEM, RUBBER_POPOVER, RUBBER_TOOLTIP};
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
    RUBBER_LED, RUBBER_LED_NEG, RUBBER_LED_POS, RUBBER_LED_PRIMARY, RUBBER_LED_WARN, RUBBER_NOTICE,
    RUBBER_NOTICE_NEG, RUBBER_NOTICE_POS, RUBBER_NOTICE_PRIMARY, RUBBER_NOTICE_WARN,
    RUBBER_READOUT, RUBBER_READOUT_NEG, RUBBER_READOUT_POS, RUBBER_SKELETON,
};

/// Soft Rubber's default scrollbar metrics: 6 pt pill track/thumb inset 2 pt
/// from the port edge with a 24 pt minimum thumb length.
pub const RUBBER_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Soft Rubber's pop-up metrics: a 120 ms ease-out scale in from 97 %, an
/// 80 ms fade out, 8 pt from the window's edge at least, and a 35 % dim behind a
/// modal.
pub const RUBBER_POPUP_METRICS: PopupMetrics = PopupMetrics {
    enter: PopupMotion {
        ms: 120,
        curve: Curve::EaseOut.to_core(),
        scale: 0.97,
        slide: 0.0,
        fade: false,
    },
    exit: PopupMotion {
        ms: 80,
        curve: Curve::Ease.to_core(),
        scale: 1.0,
        slide: 0.0,
        fade: true,
    },
    margin: 8.0,
    dim: 0.35,
};

/// Soft Rubber, the tactile material feel, including pillowed borderless
/// Positive (Smoked Emerald), Negative (Smoked Crimson), and Warning (Smoked
/// Amber) finishes.
pub static RUBBER: Feel = Feel::new(
    "Soft Rubber",
    Kernel {
        key: PartRow::of([
            &RUBBER_KEY,
            &RUBBER_DOME,
            &RUBBER_POSITIVE,
            &RUBBER_NEGATIVE,
            &RUBBER_KEY,
        ]),
        focus_ring: PartRow::all(&FOCUS_RING),
        field_ring: PartRow::all(&FIELD_RING),
        base: PartRow::all(&RUBBER_DECK),
        sunken: PartRow::all(&RUBBER_BAY),
        raised: PartRow::all(&RUBBER_RAISED),
        float: PartRow::all(&RUBBER_FLOAT),
    },
    RUBBER_SCROLL_METRICS,
)
.popup(RUBBER_POPUP_METRICS)
.with_glyphs(&RUBBER_GLYPHS)
.part(Part::ROW, &RUBBER_ROW)
.row(
    Part::ROW_MARK,
    PartRow::of([
        &RUBBER_MARK_TINT,
        &RUBBER_MARK_PIVOT,
        &RUBBER_MARK_TINT,
        &RUBBER_MARK_TINT,
        &RUBBER_MARK_STALE,
    ]),
)
.part(Part::TABLE_HEAD, &RUBBER_TABLE_HEAD)
.part(Part::MENU_ITEM, &RUBBER_MENU_ITEM)
.part(Part::POPOVER, &RUBBER_POPOVER)
.part(Part::TOOLTIP, &RUBBER_TOOLTIP)
.part(Part::MICRO_KEY, &RUBBER_MICRO_KEY)
.part(Part::SEGMENT_GROUP_IN_ROW, &RUBBER_SEG_GROUP_IN_ROW)
.part(Part::SEGMENT_GROUP, &RUBBER_SEG_GROUP)
.row(
    Part::GROUP_SEGMENT,
    PartRow::of([
        &RUBBER_GROUP_SEG,
        &RUBBER_GROUP_SEG,
        &RUBBER_GROUP_SEG_POS,
        &RUBBER_GROUP_SEG_NEG,
        &RUBBER_GROUP_SEG_WARN,
    ]),
)
.part(Part::SEGMENT_RING, &RUBBER_SEGMENT_RING)
.part(Part::HINT, &RUBBER_HINT)
.part(Part::STRIP, &RUBBER_STRIP)
.row(
    Part::STRIP_SEGMENT,
    PartRow::of([
        &RUBBER_STRIP_SEG,
        &RUBBER_STRIP_SEG,
        &RUBBER_STRIP_SEG_POS,
        &RUBBER_STRIP_SEG_NEG,
        &RUBBER_STRIP_SEG_WARN,
    ]),
)
.part(Part::STRIP_KEY, &RUBBER_STRIP_KEY)
.row(
    Part::CHIP,
    PartRow::of([
        &RUBBER_CHIP,
        &RUBBER_CHIP_PRIMARY,
        &RUBBER_CHIP_POS,
        &RUBBER_CHIP_NEG,
        &RUBBER_CHIP_WARN,
    ]),
)
.row(
    Part::LED,
    PartRow::of([
        &RUBBER_LED,
        &RUBBER_LED_PRIMARY,
        &RUBBER_LED_POS,
        &RUBBER_LED_NEG,
        &RUBBER_LED_WARN,
    ]),
)
.row(
    Part::READOUT,
    PartRow::of([
        &RUBBER_READOUT,
        &RUBBER_READOUT,
        &RUBBER_READOUT_POS,
        &RUBBER_READOUT_NEG,
        &RUBBER_READOUT,
    ]),
)
.row(
    Part::NOTICE,
    PartRow::of([
        &RUBBER_NOTICE,
        &RUBBER_NOTICE_PRIMARY,
        &RUBBER_NOTICE_POS,
        &RUBBER_NOTICE_NEG,
        &RUBBER_NOTICE_WARN,
    ]),
)
.part(Part::SKELETON, &RUBBER_SKELETON)
.part(Part::CHECK, &RUBBER_CHECK)
.with(Part::CHECK, Finish::Primary, &RUBBER_CHECK_PRIMARY)
.part(Part::TRACK, &RUBBER_TRACK)
.row(
    Part::FILL,
    PartRow::of([
        &RUBBER_FILL,
        &RUBBER_FILL_PRIMARY,
        &RUBBER_FILL_POS,
        &RUBBER_FILL_NEG,
        &RUBBER_FILL_WARN,
    ]),
)
.part(Part::THUMB, &RUBBER_THUMB)
.part(Part::RADIO, &RUBBER_RADIO)
.with(Part::RADIO, Finish::Primary, &RUBBER_RADIO_PRIMARY)
.with_catalog(&PANELS);

/// Compile-time budget check: Soft Rubber stays within `kui-widgets`'s part caps.
const _: () = assert!(RUBBER.fits(), "RUBBER stays within its parts' caps");

/// Compile-time idle proof: Soft Rubber declares no ambient effects (§5 #2, §7.3 #4).
const _: () = assert!(RUBBER.idles(), "RUBBER idles at rest");

/// Complete Soft Rubber bundle: [`DARK_TITANIUM`] chrome, [`PERSIMMON`] accent,
/// and [`RUBBER`] feel.
pub const THEME: Theme = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);
