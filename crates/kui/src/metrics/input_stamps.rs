//! How input was stamped: with the OS event time, or with the receive time
//! because the OS time was missing or untrusted.
//!
//! Process-wide: the host has one event clock for every window.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

/// Stamp counts since the process started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct InputStampCounts {
    /// Stamped with the OS event time.
    pub os: u64,
    /// Stamped with the receive time.
    pub fallback: u64,
}

static OS: AtomicU64 = AtomicU64::new(0);
static FALLBACK: AtomicU64 = AtomicU64::new(0);

/// Count one stamp (the host's event clock). Relaxed: a counter that orders
/// nothing and is read only for reports.
#[inline]
pub(crate) fn note_input_stamp(os: bool) {
    let counter = if os { &OS } else { &FALLBACK };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// The counts so far.
pub fn input_stamp_counts() -> InputStampCounts {
    InputStampCounts {
        os: OS.load(Ordering::Relaxed),
        fallback: FALLBACK.load(Ordering::Relaxed),
    }
}
