//! Layout overflow telemetry.
//!
//! Layout containers (Stack, Padding, SafeAreaInset, Toolbar, TabBar, KeyedList)
//! call [`Rect::check_local_bounds`] after placing each child to verify the
//! local origin is plausible. Historically that check was a `debug_assert!`
//! panic, which catches one real bug (absolute screen coordinates leaking
//! into a child's local-bounds slot) but also fires whenever a container's
//! children legitimately overflow at a small viewport. The viewport-sensitive
//! heuristic conflates two distinct conditions.
//!
//! This module replaces the panic with a structured signal:
//!
//! - The check still detects the "obviously absolute coordinate" case
//!   (`|origin| > 1e6`) and `debug_assert!`s on it — that's a true invariant.
//! - The softer "looks larger than parent" heuristic now records a
//!   [`LayoutOverflowEvent`] on an optional thread-local sink and emits
//!   `tracing::warn!`. Tests opt into the sink via
//!   [`install_overflow_sink`] (or `kui_test::Harness::layout_overflows`)
//!   and drain it with [`drain_layout_overflows`].
//!
//! Why optional sink: production never allocates. Tests install the sink
//! once per harness build, drain at any point, and remove it when the
//! harness drops.

use std::cell::RefCell;

use crate::layout::{Point, Size};

/// A single layout-overflow event.
///
/// Recorded when [`Rect::check_local_bounds`] finds a child's local origin
/// sitting outside the viewport-sensitive "looks-local" heuristic but inside
/// the absolute panic threshold. Fields are passive — the event is a
/// *report*, not an error. Tests can inspect these to assert on overflow
/// shape; the layout system itself does not act on them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutOverflowEvent {
    /// Container that observed the overflow (`"Stack"`, `"Padding"`, etc.).
    pub container_type: &'static str,
    /// Window-space origin of the container that observed the overflow.
    /// Set by containers that know their absolute placement (the Stack sets
    /// it from the bounds passed to `layout_children`); other call sites
    /// leave it at `Point::ZERO` and the overlay falls back to skipping the
    /// precise box for those.
    pub container_origin: Point,
    /// Container's own bounds size when the check ran.
    pub container_size: Size,
    /// Local origin of the offending child.
    pub local_origin: Point,
    /// Size of the offending child.
    pub child_size: Size,
}

impl LayoutOverflowEvent {
    /// The overhang on the x axis — how far past the heuristic threshold
    /// the child sits. Positive means the child overflows toward the right;
    /// negative means it sits behind the parent's leading edge.
    #[must_use]
    pub fn overhang_x(&self) -> f32 {
        let threshold = (self.container_size.width * 2.0).max(100.0);
        if self.local_origin.x.abs() > threshold {
            self.local_origin.x.signum() * (self.local_origin.x.abs() - threshold)
        } else {
            0.0
        }
    }

    /// The overhang on the y axis. See [`Self::overhang_x`].
    #[must_use]
    pub fn overhang_y(&self) -> f32 {
        let threshold = (self.container_size.height * 2.0).max(100.0);
        if self.local_origin.y.abs() > threshold {
            self.local_origin.y.signum() * (self.local_origin.y.abs() - threshold)
        } else {
            0.0
        }
    }

    /// True geometric overhang past the container's left edge
    /// (container-local coords). Zero if the child does not cross it.
    /// Unlike [`Self::overhang_x`] (a detection heuristic), this reflects
    /// real `origin + size` vs `container_size` geometry and is what the
    /// debug overlay and `assert_no_layout_overflows` render/report.
    #[must_use]
    pub fn overflow_left(&self) -> f32 {
        (-self.local_origin.x).max(0.0)
    }

    /// True geometric overhang past the container's top edge.
    #[must_use]
    pub fn overflow_top(&self) -> f32 {
        (-self.local_origin.y).max(0.0)
    }

    /// True geometric overhang past the container's right edge.
    #[must_use]
    pub fn overflow_right(&self) -> f32 {
        (self.local_origin.x + self.child_size.width - self.container_size.width).max(0.0)
    }

    /// True geometric overhang past the container's bottom edge.
    #[must_use]
    pub fn overflow_bottom(&self) -> f32 {
        (self.local_origin.y + self.child_size.height - self.container_size.height).max(0.0)
    }
}

thread_local! {
    static OVERFLOW_SINK: RefCell<Option<Vec<LayoutOverflowEvent>>> = const { RefCell::new(None) };
}

/// Install a thread-local sink that captures every [`LayoutOverflowEvent`]
/// the current thread observes from this point forward.
///
/// Returns a guard that drains and removes the sink when dropped. If a
/// sink is already installed (e.g. nested test scopes), the inner install
/// reuses the existing sink rather than nesting — the [`drain_layout_overflows`]
/// call still returns all events recorded since installation, but inner
/// guard drops do not remove the outer sink.
#[must_use]
pub fn install_overflow_sink() -> OverflowSinkGuard {
    let installed = OVERFLOW_SINK.with(|sink| {
        let mut slot = sink.borrow_mut();
        if slot.is_none() {
            *slot = Some(Vec::new());
            true
        } else {
            false
        }
    });
    OverflowSinkGuard { installed }
}

/// RAII guard returned by [`install_overflow_sink`]. Removes the sink on
/// drop iff this guard installed it (nested installs are no-ops).
pub struct OverflowSinkGuard {
    installed: bool,
}

impl OverflowSinkGuard {
    /// Returns `true` if this guard actually installed the sink (i.e., it was
    /// not a nested install). Only the owning guard should drain events;
    /// nested guards share the same sink but must not steal its events.
    #[inline]
    pub fn is_owner(&self) -> bool {
        self.installed
    }
}

impl Drop for OverflowSinkGuard {
    fn drop(&mut self) {
        if self.installed {
            OVERFLOW_SINK.with(|sink| {
                sink.borrow_mut().take();
            });
        }
    }
}

/// Drain all overflow events recorded on the current thread's sink since
/// the last call. Returns an empty vec if no sink is installed.
#[must_use]
pub fn drain_layout_overflows() -> Vec<LayoutOverflowEvent> {
    OVERFLOW_SINK.with(|sink| {
        sink.borrow_mut()
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    })
}

/// Peek at the count of recorded events without draining. Returns 0 if no
/// sink is installed.
#[must_use]
pub fn peek_layout_overflow_count() -> usize {
    OVERFLOW_SINK.with(|sink| sink.borrow().as_ref().map_or(0, Vec::len))
}

/// Record a layout-overflow event. Called by [`Rect::check_local_bounds`]
/// when the heuristic fires (debug builds only) and by the Stack / Grid
/// geometric overflow checks (all builds). Pushes to the thread-local
/// sink iff one is installed; drained by the debug overflow overlay and the
/// test harness via [`drain_layout_overflows`]. No console logging — a
/// persistent overflow would otherwise warn once per frame and spam the log.
pub(crate) fn record_overflow(event: LayoutOverflowEvent) {
    OVERFLOW_SINK.with(|sink| {
        if let Some(events) = sink.borrow_mut().as_mut() {
            events.push(event);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_records_and_drains() {
        let _guard = install_overflow_sink();
        record_overflow(LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(500.0, 0.0),
            child_size: Size::new(50.0, 50.0),
        });
        record_overflow(LayoutOverflowEvent {
            container_type: "Padding",
            container_origin: Point::ZERO,
            container_size: Size::new(200.0, 200.0),
            local_origin: Point::new(0.0, 600.0),
            child_size: Size::new(50.0, 50.0),
        });
        let events = drain_layout_overflows();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].container_type, "Stack");
        assert_eq!(events[1].container_type, "Padding");

        // Drain again — should be empty.
        let again = drain_layout_overflows();
        assert!(again.is_empty());
    }

    #[test]
    fn no_sink_means_no_capture_but_no_panic() {
        // No sink installed.
        record_overflow(LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(500.0, 0.0),
            child_size: Size::new(50.0, 50.0),
        });
        let events = drain_layout_overflows();
        assert!(events.is_empty());
    }

    #[test]
    fn overhang_math() {
        let event = LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(300.0, -250.0),
            child_size: Size::new(50.0, 50.0),
        };
        // threshold_x = max(2*100, 100) = 200. overhang_x = +300 - 200 = +100.
        assert!((event.overhang_x() - 100.0).abs() < 0.01);
        // threshold_y = 200. local_origin.y = -250 → overhang -50.
        assert!((event.overhang_y() - (-50.0)).abs() < 0.01);
    }

    #[test]
    fn overhang_is_zero_inside_threshold() {
        let event = LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(150.0, 150.0),
            child_size: Size::new(50.0, 50.0),
        };
        assert_eq!(event.overhang_x(), 0.0);
        assert_eq!(event.overhang_y(), 0.0);
    }

    #[test]
    fn peek_count_without_drain() {
        let _guard = install_overflow_sink();
        assert_eq!(peek_layout_overflow_count(), 0);
        record_overflow(LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(500.0, 0.0),
            child_size: Size::new(50.0, 50.0),
        });
        assert_eq!(peek_layout_overflow_count(), 1);
        // Peek does not drain.
        assert_eq!(peek_layout_overflow_count(), 1);
        let events = drain_layout_overflows();
        assert_eq!(events.len(), 1);
        assert_eq!(peek_layout_overflow_count(), 0);
    }

    #[test]
    fn geometric_overhang_right_and_bottom() {
        // Child 732 wide at x=-68 in a 596-wide container: right edge =
        // -68 + 732 = 664 -> overflow_right = 664 - 596 = 68; left = 68.
        let e = LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::new(10.0, 20.0),
            container_size: Size::new(596.0, 40.0),
            local_origin: Point::new(-68.0, 0.0),
            child_size: Size::new(732.0, 40.0),
        };
        assert!((e.overflow_left() - 68.0).abs() < 0.01);
        assert!((e.overflow_right() - 68.0).abs() < 0.01);
        assert_eq!(e.overflow_top(), 0.0);
        assert_eq!(e.overflow_bottom(), 0.0);
        assert_eq!(e.container_origin, Point::new(10.0, 20.0));
    }

    #[test]
    fn geometric_overhang_zero_when_contained() {
        let e = LayoutOverflowEvent {
            container_type: "Stack",
            container_origin: Point::ZERO,
            container_size: Size::new(100.0, 100.0),
            local_origin: Point::new(10.0, 10.0),
            child_size: Size::new(50.0, 50.0),
        };
        assert_eq!(e.overflow_left(), 0.0);
        assert_eq!(e.overflow_right(), 0.0);
        assert_eq!(e.overflow_top(), 0.0);
        assert_eq!(e.overflow_bottom(), 0.0);
    }
}
