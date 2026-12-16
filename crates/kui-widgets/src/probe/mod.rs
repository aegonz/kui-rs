//! Neutral probe scheme, palette, feel, and theme for `kui-widgets`'s own
//! tests, doctests, and `ab` benchmarks (no named product look).

mod kernel;
mod panels;
mod scheme;
mod widgets;

pub use scheme::{PALETTE, SCHEME};

use crate::feel::{Curve, Feel, Kernel, Part, PartRow, PopupMetrics, PopupMotion, ScrollMetrics};
use crate::look::Theme;
use crate::probe::kernel::{
    PROBE_BAY, PROBE_DECK, PROBE_FIELD_RING, PROBE_FLOAT, PROBE_KEY, PROBE_PRIMARY, PROBE_RAISED,
    PROBE_RING,
};
pub use crate::probe::panels::PANELS;
use crate::probe::widgets::{
    PROBE_CHIP, PROBE_HINT, PROBE_LED, PROBE_MICRO_KEY, PROBE_READOUT, PROBE_ROW, PROBE_ROW_MARK,
    PROBE_SEGMENT, PROBE_SEGMENT_RING, PROBE_TABLE_HEAD,
};

/// Neutral probe scrollbar metrics.
pub const SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Neutral probe pop-up metrics: a 100 ms linear scale in from 97 %, a
/// 60 ms fade out, a 6 pt margin and a 25 % dim.
pub const POPUP_METRICS: PopupMetrics = PopupMetrics {
    enter: PopupMotion {
        ms: 100,
        curve: Curve::Linear.to_core(),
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
    margin: 6.0,
    dim: 0.25,
};

/// Neutral probe feel used by `kui-widgets` tests, doctests, and `ab` loads.
pub static FEEL: Feel = Feel::new(
    "Probe",
    Kernel {
        key: PartRow::of([
            &PROBE_KEY,
            &PROBE_PRIMARY,
            &PROBE_KEY,
            &PROBE_KEY,
            &PROBE_KEY,
        ]),
        focus_ring: PartRow::all(&PROBE_RING),
        field_ring: PartRow::all(&PROBE_FIELD_RING),
        base: PartRow::all(&PROBE_DECK),
        sunken: PartRow::all(&PROBE_BAY),
        raised: PartRow::all(&PROBE_RAISED),
        float: PartRow::all(&PROBE_FLOAT),
    },
    SCROLL_METRICS,
)
.popup(POPUP_METRICS)
.part(Part::ROW, &PROBE_ROW)
.part(Part::ROW_MARK, &PROBE_ROW_MARK)
.part(Part::TABLE_HEAD, &PROBE_TABLE_HEAD)
.part(Part::MICRO_KEY, &PROBE_MICRO_KEY)
.part(Part::SEGMENT_GROUP_IN_ROW, &PROBE_BAY)
.part(Part::SEGMENT_GROUP, &PROBE_BAY)
.part(Part::GROUP_SEGMENT, &PROBE_SEGMENT)
.part(Part::SEGMENT_RING, &PROBE_SEGMENT_RING)
.part(Part::HINT, &PROBE_HINT)
.part(Part::STRIP, &PROBE_BAY)
.part(Part::STRIP_SEGMENT, &PROBE_SEGMENT)
.part(Part::STRIP_KEY, &PROBE_MICRO_KEY)
.part(Part::CHIP, &PROBE_CHIP)
.part(Part::LED, &PROBE_LED)
.part(Part::READOUT, &PROBE_READOUT)
.with_catalog(&PANELS);

const _: () = assert!(FEEL.fits(), "probe feel stays within its parts' caps");

/// Neutral probe theme bundle.
pub const THEME: Theme = Theme::new(SCHEME, PALETTE, &FEEL);

/// The instant the wait figures' cycles count from.
///
/// A test whose window's clock starts on it (or a whole number of cycles
/// after) sees each figure at the same place of its turn and breath in
/// every run, whatever ran before it in the process.
#[must_use]
pub fn cycle_epoch() -> std::time::Instant {
    crate::cycle::instant()
}
