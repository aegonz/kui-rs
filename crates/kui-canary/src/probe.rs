//! Harness-side readings a scene records during a T1 or T2 run.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kui::component::{EventTimestamp, InputEvent, PointerSignalEvent};
use kui::input::{Modifiers, MouseButton, ScrollDelta};
use kui_perf_schema::{Metric, NotCapturedReason};
use kui_test::Harness;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::census::harness_element_count;

/// Structural readings of a replica (K-replica, K-reproduce).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicaReadings {
    /// Elements in the mounted tree after warm-up.
    pub element_count: Metric<u64>,
    /// Retained boundary sections in the warm frame.
    pub boundary_sections: Metric<u64>,
    /// Full relayout passes over `relayout_frames` measured frames (PERF-06).
    pub full_relayout_passes: Metric<u64>,
    /// Frames `full_relayout_passes` covers.
    pub relayout_frames: u64,
}

impl ReplicaReadings {
    /// Nothing recorded, for `reason`.
    pub const fn not_captured(reason: NotCapturedReason) -> Self {
        Self {
            element_count: Metric::NotCaptured(reason),
            boundary_sections: Metric::NotCaptured(reason),
            full_relayout_passes: Metric::NotCaptured(reason),
            relayout_frames: 0,
        }
    }
}

struct ProbeState {
    readings: ReplicaReadings,
    base_relayouts: Option<u64>,
}

/// Records [`ReplicaReadings`] from the `Scene` hooks of a harness run.
pub struct HarnessProbe {
    relayout_window_end: u64,
    state: Mutex<ProbeState>,
}

impl HarnessProbe {
    /// Count full relayouts over frames `0..relayout_window_end`.
    pub const fn new(relayout_window_end: u64) -> Self {
        Self {
            relayout_window_end,
            state: Mutex::new(ProbeState {
                readings: ReplicaReadings::not_captured(NotCapturedReason::NoFramesRecorded),
                base_relayouts: None,
            }),
        }
    }

    /// Call from `Scene::after_warmup`.
    ///
    /// Production windows start with the AccessKit latch off, so the probe
    /// switches it off as kui-table's canonical benches do.
    pub fn after_warmup(&self, harness: &mut Harness) {
        harness
            .container_mut()
            .set_accessibility_activation(Arc::new(AtomicBool::new(false)));
        let elements = harness_element_count(harness);
        let sections = harness
            .container_mut()
            .render_recorded()
            .boundary_slices()
            .len() as u64;
        let mut state = self.state.lock();
        state.readings.element_count = Metric::Measured(elements);
        state.readings.boundary_sections = Metric::Measured(sections);
    }

    /// Call first in `Scene::drive_input`: frames before `frame` are complete.
    pub fn before_frame(&self, harness: &Harness, frame: u64) {
        let passes = harness.full_relayout_passes();
        let mut state = self.state.lock();
        let base = *state.base_relayouts.get_or_insert(passes);
        if frame <= self.relayout_window_end {
            state.readings.full_relayout_passes = Metric::Measured(passes.saturating_sub(base));
            state.readings.relayout_frames = frame;
        }
    }

    /// The readings so far.
    pub fn readings(&self) -> ReplicaReadings {
        self.state.lock().readings.clone()
    }
}

/// Dispatch a pointer move into the container without pumping.
///
/// The offscreen driver's next `pump_timed` then measures the frame the move
/// caused, instead of a harness helper pumping it before the timed window.
pub fn move_pointer(harness: &mut Harness, x: f32, y: f32) {
    let _ = harness
        .container_mut()
        .handle_input_outcome(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
}

/// Dispatch a pixel wheel sample without pumping.
pub fn scroll_at(harness: &mut Harness, dx: f64, dy: f64, x: f32, y: f32) {
    let _ = harness
        .container_mut()
        .handle_pointer_signal_input(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
}

/// Dispatch a left-button press or release without pumping.
pub fn press_at(harness: &mut Harness, pressed: bool, x: f32, y: f32) {
    let _ = harness
        .container_mut()
        .handle_input_outcome(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            modifiers: Modifiers::empty(),
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
}

#[cfg(test)]
mod tests {
    use kui::{TextView, VStack};
    use kui_perf_schema::Metric;
    use kui_test::Harness;

    use super::*;

    #[test]
    fn records_elements_sections_and_the_relayout_window() {
        let mut harness =
            Harness::new(|| Box::new(VStack::new((TextView::new("a"), TextView::new("b")))));
        harness.pump_until_idle();
        let probe = HarnessProbe::new(3);
        probe.after_warmup(&mut harness);
        for frame in 0..=5 {
            probe.before_frame(&harness, frame);
            harness.pump();
        }
        let readings = probe.readings();
        assert!(
            readings
                .element_count
                .measured()
                .is_some_and(|count| *count >= 3)
        );
        assert_eq!(readings.boundary_sections, Metric::Measured(0));
        assert_eq!(
            readings.relayout_frames, 3,
            "the window closes at its end frame"
        );
        assert!(readings.full_relayout_passes.is_measured());
    }

    #[test]
    fn readings_start_not_captured() {
        let readings = HarnessProbe::new(10).readings();
        assert!(!readings.element_count.is_measured());
        assert_eq!(readings.relayout_frames, 0);
    }
}
