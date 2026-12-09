//! Neutral probe scheme, palette, feel, and theme for `kui-widgets`'s own
//! tests, doctests, and `ab` benchmarks (no named product look).

mod dashboard;
mod kernel;
mod scheme;
mod widgets;

pub use scheme::{PALETTE, SCHEME};

use crate::feel::{Feel, Kernel, Part, PartRow, ScrollMetrics};
use crate::look::Theme;
pub use crate::probe::dashboard::DASHBOARD;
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
.with_catalog(&DASHBOARD);

const _: () = assert!(FEEL.fits(), "probe feel stays within its parts' caps");

/// Neutral probe theme bundle.
pub const THEME: Theme = Theme::new(SCHEME, PALETTE, &FEEL);
