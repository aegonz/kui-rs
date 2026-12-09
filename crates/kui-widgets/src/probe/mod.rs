//! Neutral probe scheme, palette, feel, and theme for `kui-widgets`'s own
//! tests, doctests, and `ab` benchmarks (no named product look).

mod dashboard;
mod kernel;
mod scheme;
mod widgets;

pub use scheme::{PALETTE, SCHEME};

use crate::feel::{FINISHES, Feel, ScrollMetrics};
use crate::look::Theme;
use crate::probe::dashboard::PROBE_ACTION_PAD;
use crate::probe::kernel::{
    PROBE_BAY, PROBE_DECK, PROBE_FIELD_RING, PROBE_FLOAT, PROBE_KEY, PROBE_PRIMARY, PROBE_RAISED,
    PROBE_RING,
};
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

/// Neutral probe feel used by `kui-widgets` tests, doctests, and `ab` loads.
pub static FEEL: Feel = Feel::new(
    "Probe",
    [
        [
            &PROBE_KEY,
            &PROBE_PRIMARY,
            &PROBE_KEY,
            &PROBE_KEY,
            &PROBE_KEY,
        ],
        [&PROBE_RING; FINISHES],
        [&PROBE_FIELD_RING; FINISHES],
        [&PROBE_DECK; FINISHES],
        [&PROBE_BAY; FINISHES],
        [&PROBE_RAISED; FINISHES],
        [&PROBE_FLOAT; FINISHES],
        [&PROBE_ROW; FINISHES],
        [&PROBE_ROW; FINISHES],
        [&PROBE_ROW; FINISHES],
        [&PROBE_ROW_MARK; FINISHES],
        [&PROBE_TABLE_HEAD; FINISHES],
        [&PROBE_MICRO_KEY; FINISHES],
        [&PROBE_BAY; FINISHES],
        [&PROBE_BAY; FINISHES],
        [&PROBE_SEGMENT; FINISHES],
        [&PROBE_SEGMENT_RING; FINISHES],
        [&PROBE_HINT; FINISHES],
        [&PROBE_BAY; FINISHES],
        [&PROBE_SEGMENT; FINISHES],
        [&PROBE_MICRO_KEY; FINISHES],
        [&PROBE_BAY; FINISHES],
        [&PROBE_ACTION_PAD; FINISHES],
        [&PROBE_CHIP; FINISHES],
        [&PROBE_LED; FINISHES],
        [&PROBE_READOUT; FINISHES],
    ],
    SCROLL_METRICS,
);

const _: () = assert!(FEEL.fits(), "probe feel stays within its parts' caps");

/// Neutral probe theme bundle.
pub const THEME: Theme = Theme::new(SCHEME, PALETTE, &FEEL);
