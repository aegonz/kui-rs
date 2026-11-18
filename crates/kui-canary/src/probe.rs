//! Harness-side readings a scene records during a T1 or T2 run.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kui::component::{InputEvent, PointerGestureEvent, PointerSignalEvent};
use kui::event::WheelSequenceEvent;
use kui::input::{Modifiers, MouseButton, ScrollDelta};
use kui_perf_schema::{Distribution, Metric, NotCapturedReason};
use kui_test::Harness;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::census::harness_element_count;
use crate::workload::WorkloadReadings;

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
    /// Paint-flag clears over the same frames that walked the whole tree
    /// only because a handler marked its own paint flags (a miss of the
    /// frame's classification, caught by the mark count).
    pub paint_clear_overrides: Metric<u64>,
    /// RS-07's table readings (AT-05, AT-06); not captured elsewhere.
    pub table: Metric<TableReadings>,
    /// The B scenes' workload readings; not captured elsewhere.
    pub workload: Metric<WorkloadReadings>,
}

impl ReplicaReadings {
    /// Nothing recorded, for `reason`.
    pub const fn not_captured(reason: NotCapturedReason) -> Self {
        Self {
            element_count: Metric::NotCaptured(reason),
            boundary_sections: Metric::NotCaptured(reason),
            full_relayout_passes: Metric::NotCaptured(reason),
            relayout_frames: 0,
            paint_clear_overrides: Metric::NotCaptured(reason),
            table: Metric::NotCaptured(reason),
            workload: Metric::NotCaptured(reason),
        }
    }
}

/// RS-07's table workload readings.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableReadings {
    /// Time in the upsert call, as its caller sees it (AT-06; frame budget §2.5: ≤ 0.5 ms).
    pub upsert_caller_ns: Metric<Distribution>,
    /// Upserts issued.
    pub upserts: u64,
    /// Upserts the source refused.
    pub upserts_failed: u64,
    /// Sort intents issued.
    pub sort_intents: u64,
    /// Sort intents rejected (AT-06: "no dropped intents").
    pub sort_intents_rejected: u64,
    /// Cells mounted or reconciled per thumb-drag frame (AT-05).
    pub drag_cells_built: Metric<Distribution>,
    /// Cells realized per thumb-drag frame: the visible cells plus the
    /// grid's overscan, so more than AT-05's "visible" side.
    pub drag_realized_cells: Metric<Distribution>,
}

struct ProbeState {
    readings: ReplicaReadings,
    base_relayouts: Option<u64>,
    base_paint_clear_overrides: Option<u64>,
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
                base_paint_clear_overrides: None,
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
        // A table scene replaces this with its own readings.
        state.readings.table = Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement);
        // A B scene replaces this with its own readings.
        state.readings.workload = Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement);
    }

    /// Call first in `Scene::drive_input`: frames before `frame` are complete.
    pub fn before_frame(&self, harness: &Harness, frame: u64) {
        let passes = harness.full_relayout_passes();
        let overrides = harness.paint_clear_overrides();
        let mut state = self.state.lock();
        let base = *state.base_relayouts.get_or_insert(passes);
        let base_overrides = *state.base_paint_clear_overrides.get_or_insert(overrides);
        if frame <= self.relayout_window_end {
            state.readings.full_relayout_passes = Metric::Measured(passes.saturating_sub(base));
            state.readings.paint_clear_overrides =
                Metric::Measured(overrides.saturating_sub(base_overrides));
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
/// The dispatch helpers here stamp events on the harness's clock
/// (`Harness::next_timestamp`), not the wall clock, so a run's input
/// timeline does not depend on how fast the host ran it.
///
/// The offscreen driver's next `pump_timed` then measures the frame the move
/// caused, instead of a harness helper pumping it before the timed window.
pub fn move_pointer(harness: &mut Harness, x: f32, y: f32) {
    let timestamp = harness.next_timestamp();
    let _ = harness
        .container_mut()
        .handle_input_outcome(InputEvent::MouseMoved { x, y, timestamp });
}

/// Dispatch a pixel wheel sample without pumping.
pub fn scroll_at(harness: &mut Harness, dx: f64, dy: f64, x: f32, y: f32) {
    let timestamp = harness.next_timestamp();
    let _ = harness
        .container_mut()
        .handle_pointer_signal_input(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x,
            y,
            timestamp,
        });
}

/// Dispatch one wheel-sequence phase (a fling's direct or momentum sample) without pumping.
pub fn wheel_sequence(harness: &mut Harness, event: WheelSequenceEvent) {
    let _ = harness.container_mut().handle_wheel_sequence_input(event);
}

/// Dispatch a left-button press or release without pumping.
pub fn press_at(harness: &mut Harness, pressed: bool, x: f32, y: f32) {
    let timestamp = harness.next_timestamp();
    let _ = harness
        .container_mut()
        .handle_input_outcome(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            modifiers: Modifiers::empty(),
            x,
            y,
            timestamp,
        });
}

/// Dispatch one trackpad pan or pinch phase without pumping.
pub fn gesture(harness: &mut Harness, event: PointerGestureEvent) {
    let _ = harness.container_mut().handle_pointer_gesture_input(event);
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
            Harness::legacy(|| Box::new(VStack::new((TextView::new("a"), TextView::new("b")))));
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
        assert_eq!(readings.paint_clear_overrides, Metric::Measured(0));
    }

    #[test]
    fn readings_start_not_captured() {
        let readings = HarnessProbe::new(10).readings();
        assert!(!readings.element_count.is_measured());
        assert!(!readings.table.is_measured());
        assert!(!readings.workload.is_measured());
        assert_eq!(readings.relayout_frames, 0);
    }

    #[test]
    fn a_scene_without_a_table_reports_none_after_warm_up() {
        let mut harness = Harness::legacy(|| Box::new(TextView::new("a")));
        harness.pump_until_idle();
        let probe = HarnessProbe::new(1);
        probe.after_warmup(&mut harness);
        assert_eq!(
            probe.readings().table,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
        );
        assert_eq!(
            probe.readings().workload,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
        );
    }

    #[test]
    fn table_readings_round_trip_and_refuse_unknown_fields() {
        let mut readings = ReplicaReadings::not_captured(NotCapturedReason::NoFramesRecorded);
        readings.table = Metric::Measured(TableReadings {
            upsert_caller_ns: crate::t1::distribution(&[400_000, 12_000_000]),
            upserts: 2,
            upserts_failed: 0,
            sort_intents: 1,
            sort_intents_rejected: 0,
            drag_cells_built: crate::t1::distribution(&[30, 40]),
            drag_realized_cells: crate::t1::distribution(&[300, 300]),
        });
        let json = serde_json::to_value(&readings).expect("serialize");
        let back: ReplicaReadings = serde_json::from_value(json.clone()).expect("parse");
        assert_eq!(back, readings);
        let mut extra = json;
        extra["table"]["measured"]["cells_per_frame"] = 1.into();
        assert!(serde_json::from_value::<ReplicaReadings>(extra).is_err());
    }
}
