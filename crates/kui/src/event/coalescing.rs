//! Frame-budgeted event drain coalescing.
//!
//! The window task still receives every event in order, but replaceable bursts
//! such as pointer movement, resize, and redraw requests can be reduced to the
//! newest event before a frame is presented. Discrete input is flushed in order.

use crate::component::InputEvent;

use super::WindowEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoalesceKey {
    PointerMove,
    SurfaceSize,
    Redraw,
    /// Animation frame-interval updates emitted on monitor
    /// transitions. Only the newest value matters; intermediate ones
    /// are stale by the time the task processes them.
    FrameInterval,
    /// Display capability snapshot — only the newest matters; rapid drags
    /// across multiple monitors collapse to the final state.
    DisplayCaps,
}

#[derive(Debug, Clone)]
struct PendingCoalescedEvent {
    key: CoalesceKey,
    event: WindowEvent,
}

/// Diagnostics for one event drain pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EventDrainStats {
    /// Events accepted by the drain.
    pub input_events: usize,
    /// Events emitted after coalescing.
    pub output_events: usize,
    /// Replaceable events dropped because a newer one superseded them.
    pub coalesced_events: usize,
}

/// Coalesces replaceable event bursts while preserving discrete input order.
#[derive(Debug, Default)]
pub(crate) struct CoalescedWindowEventDrain {
    pending: Option<PendingCoalescedEvent>,
    output: Vec<WindowEvent>,
    stats: EventDrainStats,
}

impl CoalescedWindowEventDrain {
    /// An empty drain that pushes into `output`, cleared first, so a caller
    /// that hands back the last batch's storage allocates nothing (H-5). A
    /// drain with no storage of its own yet is `Self::default()`.
    pub(crate) fn with_output(mut output: Vec<WindowEvent>) -> Self {
        output.clear();
        Self {
            pending: None,
            output,
            stats: EventDrainStats::default(),
        }
    }

    /// Push one event into the drain.
    pub(crate) fn push(&mut self, event: WindowEvent) {
        self.stats.input_events += 1;

        let Some(key) = coalesce_key(&event) else {
            self.flush_pending();
            self.output.push(event);
            return;
        };

        match &mut self.pending {
            Some(pending) if pending.key == key => {
                pending.event = event;
                self.stats.coalesced_events += 1;
            }
            Some(_) => {
                self.flush_pending();
                self.pending = Some(PendingCoalescedEvent { key, event });
            }
            None => {
                self.pending = Some(PendingCoalescedEvent { key, event });
            }
        }
    }

    /// Finish the drain and return coalesced events plus stats.
    pub(crate) fn finish(mut self) -> (Vec<WindowEvent>, EventDrainStats) {
        self.flush_pending();
        self.stats.output_events = self.output.len();
        (self.output, self.stats)
    }

    fn flush_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.output.push(pending.event);
        }
    }
}

fn coalesce_key(event: &WindowEvent) -> Option<CoalesceKey> {
    match event {
        WindowEvent::Resized { .. } | WindowEvent::ScaleFactorChanged { .. } => {
            Some(CoalesceKey::SurfaceSize)
        }
        WindowEvent::RedrawRequested => Some(CoalesceKey::Redraw),
        WindowEvent::Input(InputEvent::MouseMoved { .. }) => Some(CoalesceKey::PointerMove),
        WindowEvent::FrameIntervalChanged { .. } => Some(CoalesceKey::FrameInterval),
        WindowEvent::DisplayCapsChanged { .. } => Some(CoalesceKey::DisplayCaps),
        WindowEvent::Input(_)
        | WindowEvent::PointerSignal(_)
        | WindowEvent::PointerGesture(_)
        | WindowEvent::WheelSequence(_)
        | WindowEvent::Occluded { .. }
        | WindowEvent::ThemeChanged { .. }
        | WindowEvent::AccessibilityAction(_)
        | WindowEvent::OsActivityChanged { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::component::{EventTimestamp, PointerGestureEvent, PointerSignalEvent};
    use crate::event::{
        PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
        WheelSequenceKind, WindowGeometry,
    };
    use crate::input::{Key, KeyboardEvent, Modifiers, MouseButton, PhysicalKey, ScrollDelta};

    use super::*;

    fn mouse_move(x: f32) -> WindowEvent {
        WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        })
    }

    fn keyboard_press(key: Key) -> WindowEvent {
        WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key,
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::empty(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        })
    }

    fn direct_end(id: WheelSequenceId) -> WindowEvent {
        WindowEvent::WheelSequence(WheelSequenceEvent {
            id,
            kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd {
                x: 10.0,
                y: 20.0,
                timestamp: EventTimestamp::now(),
            }),
        })
    }

    fn momentum(id: WheelSequenceId, phase: PointerMomentumPhase) -> WindowEvent {
        WindowEvent::WheelSequence(WheelSequenceEvent {
            id,
            kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                signal: PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
                    x: 10.0,
                    y: 20.0,
                    timestamp: EventTimestamp::now(),
                },
                phase,
            }),
        })
    }

    #[test]
    fn coalesces_contiguous_pointer_moves() {
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(mouse_move(1.0));
        drain.push(mouse_move(2.0));
        drain.push(mouse_move(3.0));

        let (events, stats) = drain.finish();

        assert_eq!(events.len(), 1);
        assert_eq!(stats.input_events, 3);
        assert_eq!(stats.output_events, 1);
        assert_eq!(stats.coalesced_events, 2);
        assert!(matches!(
            &events[0],
            WindowEvent::Input(InputEvent::MouseMoved { x, .. }) if *x == 3.0
        ));
    }

    #[test]
    fn flushes_pointer_before_keyboard_and_preserves_keyboard_order() {
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(mouse_move(1.0));
        drain.push(mouse_move(2.0));
        drain.push(keyboard_press(Key::Character('a')));
        drain.push(keyboard_press(Key::Character('b')));

        let (events, stats) = drain.finish();

        assert_eq!(events.len(), 3);
        assert_eq!(stats.coalesced_events, 1);
        assert!(matches!(
            &events[0],
            WindowEvent::Input(InputEvent::MouseMoved { x, .. }) if *x == 2.0
        ));
        assert!(matches!(
            &events[1],
            WindowEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('a'),
                    ..
                },
                ..
            })
        ));
        assert!(matches!(
            &events[2],
            WindowEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('b'),
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn mouse_buttons_are_never_coalesced() {
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(mouse_move(8.0));
        drain.push(WindowEvent::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: 8.0,
            y: 10.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }));

        let (events, stats) = drain.finish();

        assert_eq!(events.len(), 2);
        assert_eq!(stats.coalesced_events, 0);
        assert!(matches!(
            &events[1],
            WindowEvent::Input(InputEvent::MouseButton { pressed: true, .. })
        ));
    }

    #[test]
    fn coalesced_drain_preserves_wheel_sequence_phase_order() {
        let id = WheelSequenceId(42);
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(direct_end(id));
        drain.push(momentum(id, PointerMomentumPhase::Start));
        drain.push(momentum(id, PointerMomentumPhase::Update));
        drain.push(momentum(id, PointerMomentumPhase::End));

        let (events, stats) = drain.finish();

        assert_eq!(stats.input_events, 4);
        assert_eq!(stats.output_events, 4);
        assert_eq!(stats.coalesced_events, 0);
        assert!(matches!(
            &events[0],
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id: event_id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd { .. }),
            }) if *event_id == id
        ));
        for (event, expected) in events[1..].iter().zip([
            PointerMomentumPhase::Start,
            PointerMomentumPhase::Update,
            PointerMomentumPhase::End,
        ]) {
            assert!(matches!(
                event,
                WindowEvent::WheelSequence(WheelSequenceEvent {
                    id: event_id,
                    kind: WheelSequenceKind::Momentum(PointerMomentumEvent { phase, .. }),
                }) if *event_id == id && *phase == expected
            ));
        }
    }

    #[test]
    fn coalesces_resize_and_scale_factor_bursts_to_latest_surface_event() {
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(WindowEvent::Resized {
            geometry: WindowGeometry::from_logical_pixels(640, 480, 1.0),
        });
        drain.push(WindowEvent::ScaleFactorChanged {
            geometry: WindowGeometry::from_logical_pixels(640, 480, 2.0),
        });

        let (events, stats) = drain.finish();

        assert_eq!(events.len(), 1);
        assert_eq!(stats.coalesced_events, 1);
        assert!(matches!(
            events[0],
            WindowEvent::ScaleFactorChanged {
                geometry: WindowGeometry {
                    logical_size,
                    scale_factor: 2.0,
                },
            }
            if logical_size == crate::layout::Size::new(640.0, 480.0)
        ));
    }

    #[test]
    fn coalesces_frame_interval_bursts_to_latest_value() {
        // A rapid drag across multiple monitors fires a FrameIntervalChanged
        // event per move. Only the final monitor's rate matters; the
        // intermediate values are stale by the time the task processes
        // them.
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(WindowEvent::FrameIntervalChanged {
            interval: std::time::Duration::from_micros(16_666), // 60 Hz
        });
        drain.push(WindowEvent::FrameIntervalChanged {
            interval: std::time::Duration::from_micros(13_333), // 75 Hz
        });
        drain.push(WindowEvent::FrameIntervalChanged {
            interval: std::time::Duration::from_micros(8_333), // 120 Hz
        });

        let (events, stats) = drain.finish();

        assert_eq!(events.len(), 1);
        assert_eq!(stats.input_events, 3);
        assert_eq!(stats.output_events, 1);
        assert_eq!(stats.coalesced_events, 2);
        assert!(matches!(
            &events[0],
            WindowEvent::FrameIntervalChanged { interval }
                if *interval == std::time::Duration::from_micros(8_333)
        ));
    }

    #[test]
    fn coalesces_display_caps_change_bursts_to_latest_value() {
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(WindowEvent::DisplayCapsChanged {
            safe_for_immediate: false,
        });
        drain.push(WindowEvent::DisplayCapsChanged {
            safe_for_immediate: true,
        });

        let (events, stats) = drain.finish();
        assert_eq!(events.len(), 1);
        assert_eq!(stats.coalesced_events, 1);
        assert!(matches!(
            &events[0],
            WindowEvent::DisplayCapsChanged {
                safe_for_immediate: true
            }
        ));
    }

    #[test]
    fn os_activity_changes_pass_through_the_drain_uncoalesced() {
        let mut drain = CoalescedWindowEventDrain::default();
        drain.push(WindowEvent::OsActivityChanged {
            low_power: true,
            reduce_motion: false,
        });
        drain.push(WindowEvent::OsActivityChanged {
            low_power: false,
            reduce_motion: true,
        });

        let (events, stats) = drain.finish();
        assert_eq!(stats.coalesced_events, 0);
        assert!(matches!(
            events.as_slice(),
            [
                WindowEvent::OsActivityChanged {
                    low_power: true,
                    reduce_motion: false
                },
                WindowEvent::OsActivityChanged {
                    low_power: false,
                    reduce_motion: true
                },
            ]
        ));
    }

    /// H-5: a drain built on the last batch's storage pushes into it, so a
    /// batch allocates nothing once the storage has grown to the budget.
    #[test]
    fn a_drain_reuses_the_storage_it_was_given() {
        let mut storage = Vec::with_capacity(8);
        storage.push(WindowEvent::RedrawRequested);
        let pointer = storage.as_ptr();
        let mut drain = CoalescedWindowEventDrain::with_output(storage);
        drain.push(WindowEvent::RedrawRequested);
        drain.push(WindowEvent::Occluded { occluded: true });
        let (events, stats) = drain.finish();
        assert_eq!(events.as_ptr(), pointer, "the batch reused the storage");
        assert_eq!(events.capacity(), 8);
        assert_eq!(stats.output_events, 2, "the old contents were cleared");
    }
}
