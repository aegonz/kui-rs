//! Where every wait figure's cycles count from: one instant for the
//! process, so the spinners and busy bars of every window turn and breathe
//! in step, and one mounted later joins them where they are.

use std::sync::OnceLock;
use std::time::Instant;

use kui_core::time::FrameInstant;

/// The process's cycle epoch: the host's instant at the first read.
static EPOCH: OnceLock<Instant> = OnceLock::new();

/// The cycle epoch, as the host's instant: the Paint of the first figure
/// shown past its delay sets it, unless a test read it first (the probe
/// theme's `cycle_epoch`) to start its clock on, so that a figure is at
/// the same place of its cycle at each frame the test samples, in every
/// run, whatever ran before.
#[inline]
pub(crate) fn instant() -> Instant {
    *EPOCH.get_or_init(Instant::now)
}

/// The cycle epoch on the frame clock.
#[inline]
pub(crate) fn epoch() -> FrameInstant {
    FrameInstant::from_input(instant())
}
