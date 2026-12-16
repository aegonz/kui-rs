//! Where the wait figures' cycles count from: the host's instant the first
//! time anything reads the epoch, not the first figure's sample time.
//!
//! In a file of its own, so its test binary is its own process and its
//! figure is that process's first: with the cycles counted from the first
//! figure's sample instead, the figure here would set the count itself and
//! its steps would fall on its own clock's grid, not the epoch's.

use std::time::Duration;

use kui_core::phase::{Config, Phases};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::probe::{THEME, cycle_epoch};
use kui_widgets::{Component, Spinner, Ui};

/// A stepped spinner's step: a turn of a second in eight.
const STEP: Duration = Duration::from_millis(125);

#[derive(PartialEq)]
struct View;

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(Spinner::new().after(Duration::ZERO).stepped());
    }
}

/// A stepped spinner's clock starts a part of a step after the epoch, and
/// it is the process's first figure; still, each step it wakes for falls
/// on a whole number of steps from the epoch.
#[test]
fn a_figures_steps_fall_on_the_epochs_grid_not_its_first_samples() {
    let epoch = cycle_epoch();
    let off = Duration::from_millis(37);
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(480, 128, 2.0);
    let themes = THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(View));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 64,
        runs: 128,
        edits: 64,
        ids: 64,
    });
    let mut at = epoch + off;
    for _ in 0..16 {
        delta.reset();
        let _ = phases.frame_sampled(false, at, &mut delta);
        let wake = phases.next_paint_wake().expect("a stepped spinner wakes");
        assert!(wake > at, "a wake after its frame");
        let from_epoch = (wake - epoch).as_nanos();
        assert_eq!(
            from_epoch % STEP.as_nanos(),
            0,
            "a wake {from_epoch} ns from the epoch, off its grid by {} ns",
            from_epoch % STEP.as_nanos()
        );
        at = wake;
    }
}
