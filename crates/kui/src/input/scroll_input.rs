//! Normalized scroll input shared by the wheel (`PointerSignalEvent`)
//! and trackpad (`PointerGestureEvent`) channels.
//!
//! Both channels decode into one [`ScrollInput`] so a scroll consumer
//! (ScrollView, VirtualGrid, chart) applies one code path regardless of
//! the originating device. This is the seam that prevents a channel
//! from being silently unsupported (the root cause of the trackpad bug).

use crate::component::{PointerGestureEvent, PointerSignalEvent};
use crate::input::{ScrollDelta, TouchPhase};

/// Which physical device produced the scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSource {
    /// Discrete mouse-wheel ticks (`ScrollDelta::Lines`).
    Wheel,
    /// High-resolution wheel / precision pixel deltas (`ScrollDelta::Pixels`).
    WheelPixels,
    /// macOS / precision trackpad pan-zoom gesture.
    Trackpad,
}

/// A device-normalized scroll sample in logical pixels.
///
/// `dx`/`dy` follow the platform convention carried by the source
/// event. Only the trackpad channel ever sets `scale` non-zero. Scroll
/// containers ignore `scale`; the chart consumes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollInput {
    pub dx: f32,
    pub dy: f32,
    pub phase: TouchPhase,
    pub source: ScrollSource,
    /// Pinch-zoom delta, carrying the raw
    /// [`PointerGestureEvent::PanZoomUpdate`]'s `scale_delta` — an
    /// **additive** zoom delta where `0.0` = no zoom this sample.
    ///
    /// This is NOT a multiplicative factor: do not multiply a running
    /// scale by it (`running * scale` collapses to zero on every
    /// wheel / no-zoom sample, since those are `0.0`). Apply it the
    /// way you'd apply `scale_delta` — additively, or as `1.0 + scale`
    /// if you need a factor — matching the gesture event's own
    /// convention.
    ///
    /// Wheel scrolls and the gesture lifecycle markers
    /// (`PanZoomStart` / `PanZoomEnd` / `PanZoomCancel`) always set
    /// `scale = 0.0`.
    pub scale: f32,
}

impl ScrollInput {
    /// Decode a wheel/pointer-signal scroll event.
    pub fn from_signal(event: &PointerSignalEvent) -> Self {
        // The vocabulary grows by addition: a signal this decoder does not
        // know moves nothing.
        let PointerSignalEvent::Scroll { delta, .. } = event else {
            return Self {
                dx: 0.0,
                dy: 0.0,
                phase: TouchPhase::Moved,
                source: ScrollSource::Wheel,
                scale: 0.0,
            };
        };
        let (dx, dy) = delta.content_delta_pixels();
        let source = match delta {
            ScrollDelta::Lines { .. } => ScrollSource::Wheel,
            ScrollDelta::Pixels { .. } => ScrollSource::WheelPixels,
        };
        Self {
            dx,
            dy,
            phase: TouchPhase::Moved,
            source,
            scale: 0.0,
        }
    }

    /// Decode a trackpad pan-zoom gesture event. Lifecycle markers carry no
    /// motion; only `PanZoomUpdate` moves. Cancellation remains distinct from
    /// normal completion so scroll physics discards velocity rather than
    /// launching momentum.
    pub fn from_gesture(event: &PointerGestureEvent) -> Self {
        match event {
            PointerGestureEvent::PanZoomStart { .. } => Self {
                dx: 0.0,
                dy: 0.0,
                phase: TouchPhase::Started,
                source: ScrollSource::Trackpad,
                scale: 0.0,
            },
            PointerGestureEvent::PanZoomUpdate {
                pan_delta,
                scale_delta,
                ..
            } => Self {
                dx: pan_delta.0,
                dy: pan_delta.1,
                phase: TouchPhase::Moved,
                source: ScrollSource::Trackpad,
                scale: *scale_delta,
            },
            PointerGestureEvent::PanZoomEnd { .. } => Self {
                dx: 0.0,
                dy: 0.0,
                phase: TouchPhase::Ended,
                source: ScrollSource::Trackpad,
                scale: 0.0,
            },
            PointerGestureEvent::PanZoomCancel { .. } => Self {
                dx: 0.0,
                dy: 0.0,
                phase: TouchPhase::Cancelled,
                source: ScrollSource::Trackpad,
                scale: 0.0,
            },
            // A gesture this decoder does not know moves nothing.
            _ => Self {
                dx: 0.0,
                dy: 0.0,
                phase: TouchPhase::Moved,
                source: ScrollSource::Trackpad,
                scale: 0.0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;

    #[test]
    fn gesture_update_maps_pan_delta_to_dx_dy() {
        let ev = PointerGestureEvent::PanZoomUpdate {
            pan_delta: (3.0, -7.0),
            scale_delta: 0.0,
            x: 10.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        };
        let si = ScrollInput::from_gesture(&ev);
        assert_eq!((si.dx, si.dy), (3.0, -7.0));
        assert_eq!(si.phase, TouchPhase::Moved);
        assert_eq!(si.source, ScrollSource::Trackpad);
    }

    #[test]
    fn gesture_lifecycle_markers_carry_no_motion() {
        let start = PointerGestureEvent::PanZoomStart {
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        let end = PointerGestureEvent::PanZoomEnd {
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        let cancel = PointerGestureEvent::PanZoomCancel {
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        assert_eq!(ScrollInput::from_gesture(&start).phase, TouchPhase::Started);
        assert_eq!(ScrollInput::from_gesture(&end).phase, TouchPhase::Ended);
        assert_eq!(
            ScrollInput::from_gesture(&cancel).phase,
            TouchPhase::Cancelled
        );
        assert_eq!(ScrollInput::from_gesture(&start).dx, 0.0);
        assert_eq!(ScrollInput::from_gesture(&cancel).dx, 0.0);
    }

    #[test]
    fn signal_pixels_maps_directly() {
        let ev = PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 4.0, y: 9.0 },
            x: 1.0,
            y: 2.0,
            timestamp: EventTimestamp::now(),
        };
        let si = ScrollInput::from_signal(&ev);
        assert_eq!((si.dx, si.dy), (4.0, 9.0));
        assert_eq!(si.phase, TouchPhase::Moved);
        assert_eq!(si.source, ScrollSource::WheelPixels);
        // No-zoom sentinel: wheel/signal scrolls never pinch.
        assert_eq!(si.scale, 0.0);
    }

    #[test]
    fn signal_lines_maps_to_wheel_source() {
        let ev = PointerSignalEvent::Scroll {
            delta: ScrollDelta::Lines { x: 0.0, y: -3.0 },
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        let si = ScrollInput::from_signal(&ev);
        assert_eq!(si.source, ScrollSource::Wheel);
        // `Lines` deltas scale by LINE_SCROLL_PIXELS (= 20.0, see
        // `crates/kui-host/src/input/mouse.rs`).
        assert_eq!(si.dy, -3.0 * 20.0);
        assert_eq!(si.scale, 0.0);
    }
}

/// Signed residual bank for sub-threshold precise scroll deltas
/// (audit C-076).
///
/// macOS precision trackpads deliver ~0.1–0.3 px deltas at up to 120 Hz
/// during slow, deliberate scrolling. Scroll surfaces reject per-event
/// deltas below [`Self::THRESHOLD`] as noise; without banking, that
/// rejection makes slow scrolling produce zero motion (the surface is
/// immobile below ~60 px/s of input). `apply` banks every delta and
/// releases the full accumulated value once its magnitude crosses the
/// threshold, so no input is ever lost — while alternating jitter still
/// cancels, because the residual is signed.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PreciseDeltaBank {
    x: f32,
    y: f32,
}

impl PreciseDeltaBank {
    /// Per-event noise threshold shared by ScrollView and VirtualGrid.
    pub(crate) const THRESHOLD: f32 = 0.5;

    /// Bank only axes this surface can currently move in the sample's
    /// direction. An accepted sub-threshold sample is owned by this surface
    /// even before it releases; ancestors must not bank the same pixels too.
    pub(crate) fn apply_filtered(
        &mut self,
        dx: f32,
        dy: f32,
        accept_x: bool,
        accept_y: bool,
    ) -> BankedDelta {
        let (out_x, owns_x) = bank_axis(&mut self.x, dx, accept_x);
        let (out_y, owns_y) = bank_axis(&mut self.y, dy, accept_y);
        BankedDelta {
            dx: out_x,
            dy: out_y,
            owns_sample: owns_x || owns_y,
        }
    }

    /// A new/cancelled gesture must not inherit fractional input from the
    /// prior transaction.
    pub(crate) fn reset(&mut self) {
        self.x = 0.0;
        self.y = 0.0;
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BankedDelta {
    pub dx: f32,
    pub dy: f32,
    /// At least one non-zero axis was accepted by this surface. This remains
    /// true while the delta is below threshold (or cancels prior jitter), so
    /// event bubbling cannot duplicate the bank in an ancestor.
    pub owns_sample: bool,
}

fn bank_axis(residual: &mut f32, delta: f32, accept: bool) -> (f32, bool) {
    if delta == 0.0 {
        return (0.0, false);
    }
    if !accept {
        // Direction/edge ownership changed. A residual consumed by the old
        // surface cannot be replayed later without double-counting.
        *residual = 0.0;
        return (0.0, false);
    }
    *residual += delta;
    let out = if residual.abs() >= PreciseDeltaBank::THRESHOLD {
        std::mem::take(residual)
    } else {
        0.0
    };
    (out, true)
}

/// Whether an offset-coordinate delta can move an axis before clamping.
/// `overscroll` is zero for hard-clamped devices and the configured stretch
/// cap for a trackpad rubber-band gesture.
pub(crate) fn can_consume_offset_delta(
    current: f32,
    delta_offset: f32,
    max_scroll: f32,
    overscroll: f32,
) -> bool {
    let lower = -overscroll.max(0.0);
    let upper = max_scroll.max(0.0) + overscroll.max(0.0);
    if delta_offset < 0.0 {
        current > lower + f32::EPSILON
    } else if delta_offset > 0.0 {
        current < upper - f32::EPSILON
    } else {
        false
    }
}
