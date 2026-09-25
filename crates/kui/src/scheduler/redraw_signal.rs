//! `RedrawSignal` — the single, type-safe "request a frame" capability.
//!
//! Holds an `Arc<SchedulerBinding>` (not a raw `mpsc::Sender<()>`) and exposes
//! exactly one operation: [`RedrawSignal::notify`]. The narrowing is
//! deliberate — see [[adr-008-unify-request-a-frame]]. Before this type,
//! consumers received a `tokio::sync::mpsc::Sender<()>` whose surface
//! includes `.send().await`, an `.await` point that blocks the frame loop
//! once the bounded channel fills. Client-app's `run_replay_feed`
//! reproduced that foot-gun on 2026-05-22 — "the in-flight bar stops
//! animating after the first frame" — and the wiki had warned against it
//! in prose for months, but the type system permitted it unconditionally.
//!
//! `RedrawSignal` lifts the contract into the type system: there is no
//! `.send().await` method, only `.notify(lane)`. A notify is a lane
//! request, demand for the next slot (ADR-047 rule 2).
//! `notify(lane)` routes through `SchedulerBinding::request_frame`, which sets
//! the lane's bit in the window's `WakeSlot` when the request moves the lane
//! from clear to pending (KUI v2 V1, L1); `wake()` sets the no-lane `STATE`
//! bit. A flurry of dirty marks, animation ticks and external pings
//! collapses to one wake. Dirty-registry marks only wake the host:
//! pending marks are the host's demand, not a request.
//!
//! ## Where it comes from
//!
//! Derive a signal from a per-window scheduler:
//!
//! ```ignore
//! let signal = RedrawSignal::from_scheduler(scheduler.clone());
//! // Hand `signal` to anything that needs to ask for a redraw —
//! // background tasks, dirty registries, theme controllers, overlays.
//! signal.notify(Lane::Rebuild);
//! ```
//!
//! `SchedulerBinding::redraw_signal()` is the canonical accessor when a
//! binding is already in hand.

use std::sync::Arc;

use super::SchedulerBinding;
use crate::frame::Lane;

/// A clonable, lightweight handle for asking the per-window frame loop to
/// produce another frame. Wraps a shared `SchedulerBinding`.
///
/// See the module-level docs for the contract and motivation.
#[derive(Clone)]
pub struct RedrawSignal {
    scheduler: Arc<SchedulerBinding>,
}

impl RedrawSignal {
    /// Derive a redraw signal from the per-window scheduler binding.
    #[inline]
    pub fn from_scheduler(scheduler: Arc<SchedulerBinding>) -> Self {
        Self { scheduler }
    }

    /// Ask for a frame that does `lane`'s work. A request is demand for the
    /// next slot (ADR-047 rule 2). It is safe from any thread, including
    /// `tokio::spawn`ed tasks.
    ///
    /// Only the first request of a lane after a frame fires wakes the host;
    /// repeated calls before that frame ride the pending request.
    #[inline]
    pub fn notify(&self, lane: Lane) {
        self.scheduler.request_frame(lane);
    }

    /// Wake the host without demand. The produce attempt the wake causes
    /// reads the waker's own state; `DirtyRegistry` uses this for its marks.
    ///
    /// Bits coalesce in the window's `WakeSlot`, so repeated calls cost one
    /// wake.
    #[inline]
    pub(crate) fn wake(&self) {
        self.scheduler.wake();
    }

    /// Whether both signals reach the same window's scheduler.
    #[inline]
    pub(crate) fn same_window(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.scheduler, &other.scheduler)
    }
}

impl std::fmt::Debug for RedrawSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedrawSignal").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use crate::frame::Lane;
    use crate::interaction::ElementId;

    #[test]
    fn notify_is_lane_demand_for_the_next_slot() {
        let h = crate::test_redraw::test_redraw_harness();
        let rx = h.wake;
        h.signal.notify(Lane::Paint);
        assert!(!rx.take().is_empty(), "a request wakes the host");
        let fired = h.scheduler.fire_at(h.scheduler.current_frame_time());
        assert!(fired.lanes.contains(Lane::Paint));
        assert!(!fired.lanes.contains(Lane::Rebuild));
    }

    /// A dirty mark wakes the host, but it is not a request. The host reads
    /// pending marks itself, so a mark made during a frame and serviced by
    /// that frame never forces another one.
    #[test]
    fn a_dirty_mark_wakes_the_host_without_request_demand() {
        let h = crate::test_redraw::test_redraw_harness();
        let rx = h.wake;
        h.registry.mark_dirty(ElementId::new());
        assert!(!rx.take().is_empty(), "a mark wakes the host");
        let fired = h.scheduler.fire_at(h.scheduler.current_frame_time());
        assert!(fired.is_empty(), "{:?}", fired.lanes);
    }
}
