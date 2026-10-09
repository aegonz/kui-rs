//! Per-window frame scheduling (KUI v2, ADR-047 rule 2).
//!
//! `SchedulerBinding` owns the frame clock, the registry of typed frame
//! registrations and the host wake. The host fires it once per produce
//! attempt with [`SchedulerBinding::fire`]. The returned [`FiredDemand`] is the
//! slot's demand, and by then the binding has marked every fired target on
//! the window's dirty registry. Registering or resuming only wakes the
//! host; a firing or a lane request is demand.
//!
//! A frame request marks its lane pending in the registry, and sets the
//! lane's bit in the window's `WakeSlot` only when it moves that lane from
//! clear to pending (KUI v2 V1, L1); later requests ride the pending lane
//! until the next `fire` drains it. The window task reads the pending lanes
//! on every iteration as content demand, which waits for L(k), and its
//! `FrameScheduler` decides when a frame runs, so the binding never re-arms
//! anything.

use std::sync::{Arc, Weak};
use std::time::Instant;

use parking_lot::Mutex;

use crate::animation::AnimationClock;
use crate::app::wake::{WakeReason, WakeSlot};
use crate::frame::{Activity, ActivityState, ControlFlow, FrameDemand, FrameInfo, Lane};
#[cfg(test)]
use crate::frame::{FOREGROUND, FrameKind};
use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;

#[cfg(test)]
use super::frame_registry::frame_info_at;
use super::frame_registry::{FiredDemand, FrameRegistry, RegistrationStats};
use super::registration::FrameRegistration;

/// Per-window scheduler, shared as `Arc<SchedulerBinding>`.
pub struct SchedulerBinding {
    inner: SchedulerInner,
}

struct SchedulerInner {
    /// Source of time. Production uses `SystemAnimationClock`; tests inject
    /// `FakeAnimationClock`.
    clock: Arc<dyn AnimationClock>,
    #[cfg(test)]
    test_epoch: Instant,
    /// The window's wake slot. The first request of a lane after a `fire`
    /// sets a bit and wakes the window task; the lane's later requests send
    /// nothing until the next `fire`, so a burst costs one wake.
    wake: Arc<WakeSlot>,
    /// Last slot begin (animation sampling) and frame start (deadline admission).
    current_frame: Mutex<FrameTimes>,
    /// Typed frame registrations.
    registry: FrameRegistry,
    /// The last `FiredDemand` handed back through `recycle` (PERF-41).
    spare: Mutex<Option<FiredDemand>>,
    /// The window's dirty registry, marked with each firing's targets. Weak,
    /// because the registry holds this binding through its redraw signal.
    marks: Mutex<Weak<DirtyRegistry>>,
}

struct FrameTimes {
    begin: Instant,
    now: Instant,
    #[cfg(test)]
    slot: u64,
}

impl SchedulerBinding {
    /// Construct a binding that samples `clock` and wakes the host through
    /// the window's `wake` slot.
    pub fn new(clock: Arc<dyn AnimationClock>, wake: Arc<WakeSlot>) -> Arc<Self> {
        let now = clock.now();
        Arc::new(Self {
            inner: SchedulerInner {
                clock,
                #[cfg(test)]
                test_epoch: now,
                wake: Arc::clone(&wake),
                current_frame: Mutex::new(FrameTimes {
                    begin: now,
                    now,
                    #[cfg(test)]
                    slot: 0,
                }),
                registry: FrameRegistry::new(now, wake),
                spare: Mutex::new(None),
                marks: Mutex::new(Weak::new()),
            },
        })
    }

    /// The `begin` of the last fired slot, or the construction time before
    /// the first one.
    #[inline]
    pub fn current_frame_time(&self) -> Instant {
        self.inner.current_frame.lock().begin
    }

    /// A [`RedrawSignal`](super::RedrawSignal) for this binding.
    #[inline]
    pub fn redraw_signal(self: &Arc<Self>) -> super::RedrawSignal {
        super::RedrawSignal::from_scheduler(Arc::clone(self))
    }

    /// Register `f` to run on frames while the returned handle lives.
    ///
    /// `lane` names the work a firing needs, and `activity` says how the
    /// window's activity policy treats it (ADR-047 rule 2). Neither has a
    /// default. When `target` is `Some`, every firing marks that node on
    /// `lane`. Registering wakes the host unless its current frame already
    /// guarantees another registry observation; only a firing is demand.
    ///
    /// `f` returns [`ControlFlow::Continue`] to fire next slot,
    /// [`ControlFlow::WaitUntil`] to park until an instant, or
    /// [`ControlFlow::Break`] to pause while keeping the closure for `resume`.
    ///
    /// The window task frees cancelled closures through event-driven host
    /// maintenance, including while idle or occluded, or at the end of its
    /// current frame. Handle operations never destroy captured user values.
    /// Teardown also clears the registry, breaking captures of this binding
    /// through the closure, a redraw signal, or a dirty registry.
    /// Firing order is unspecified, deterministic for a given sequence of
    /// register/drop calls. After
    /// shutdown, registrations are already dropped and their closures are
    /// deferred until the binding drops. A late closure must therefore not
    /// strongly capture this closed binding: no window task remains to
    /// drain that new cycle. Teardown bounds destructor re-registration to
    /// 16 passes and warns if more closures remain.
    pub fn on_frame(
        self: &Arc<Self>,
        lane: Lane,
        activity: Activity,
        target: Option<ElementId>,
        f: impl FnMut(&FrameInfo) -> ControlFlow + Send + 'static,
    ) -> FrameRegistration {
        let cell = self
            .inner
            .registry
            .register(lane, activity, target, Box::new(f));
        // The full-frame guard guarantees a registry observation on the
        // immediate post-produce iteration, including rebuild-time churn.
        if !self.inner.registry.frame_covers_registration() {
            self.wake();
        }
        FrameRegistration::new(cell, Arc::downgrade(self))
    }

    /// Fire the registrations due by the frame's start (`info.now`, which a
    /// parked registration's deadline is read against, also mid-slot) and
    /// drain the slot's lane requests, then mark every fired target on the
    /// attached dirty registry. The returned [`FiredDemand`] is the slot's
    /// demand; empty means a clean slot. Hand it back with [`Self::recycle`].
    ///
    /// One host task serializes this method, reclamation and teardown.
    /// Concurrent `fire` calls are memory-safe, but can drop a registration
    /// owner's deadline.
    pub fn fire(&self, info: &FrameInfo, activity: &ActivityState) -> FiredDemand {
        *self.inner.current_frame.lock() = FrameTimes {
            begin: info.begin,
            now: info.now,
            #[cfg(test)]
            slot: info.slot.0,
        };
        let mut fired = self.inner.spare.lock().take().unwrap_or_default();
        fired.clear();
        let active = self.inner.registry.fire(info, activity, &mut fired);
        self.mark_targets(&fired);
        crate::metrics::metrics().set_active_controllers(active as u64);
        fired
    }

    /// Destroy cancelled callbacks on the window task without producing a
    /// frame. At most 256 closures drop, outside scheduler locks; another
    /// coalesced wake carries any remainder. Self-replicating destructor
    /// chains pause after 16 creating passes until other activity or teardown.
    pub(crate) fn reclaim(&self) {
        self.inner.registry.reclaim();
    }

    /// Release oversized empty maintenance buffers while the loop is idle,
    /// using its existing clock sample.
    pub(crate) fn shrink_idle_capacity(&self, now: Instant) {
        self.inner.registry.shrink_idle_capacity(now);
    }

    /// Let external loop activity resume a suspended destructor chain.
    pub(crate) fn resume_reclaim(&self) {
        self.inner.registry.resume_reclaim();
    }

    /// Cover the complete frame, including unmounts after `fire`, so their
    /// cancellations are reclaimed before returning without an extra wake.
    pub(crate) fn defer_reclaim(&self) -> impl Drop + '_ {
        self.inner.registry.defer_reclaim()
    }

    /// Clear callbacks on window-task teardown, after the final fire and
    /// outside caller-held locks. This breaks existing callback/binding
    /// cycles; late registrations retain the deferred-drop rules of `on_frame`.
    pub(crate) fn shutdown(&self) {
        self.inner.registry.clear();
    }

    /// Return a [`FiredDemand`] so the next [`Self::fire`] reuses its buffers.
    pub fn recycle(&self, fired: FiredDemand) {
        *self.inner.spare.lock() = Some(fired);
    }

    /// The earliest instant a registration or lane request needs the host.
    /// It is the last frame's start (`FrameInfo::now`) for registrations
    /// due every slot, and the deadline for parked ones. `None` when nothing
    /// is active: the window is idle.
    pub fn next_wake(&self) -> Option<Instant> {
        let now = self.inner.current_frame.lock().now;
        self.inner.registry.next_wake(now)
    }

    /// [`Self::next_wake`] without the lane requests: the registrations'
    /// wake alone, which the window task reports to its frame scheduler as
    /// `SchedulerEvent::Registrations`. The window task reads lane requests
    /// apart, through [`Self::requested_lanes`] on every iteration, as
    /// content demand that waits for L(k) (KUI v2 V1, decision 7). The wake
    /// bit a request sets on its clear-to-pending edge only wakes the task.
    pub(crate) fn next_registration_wake(&self) -> Option<(Instant, bool)> {
        let now = self.inner.current_frame.lock().now;
        self.inner.registry.next_registration_wake(now)
    }

    /// This window's registrations by what they do next, with deadlines
    /// compared to the last frame's start (`FrameInfo::now`), as in `fire`.
    pub fn registration_stats(&self) -> RegistrationStats {
        let now = self.inner.current_frame.lock().now;
        self.inner.registry.stats(now)
    }

    /// Ask for a frame that does `lane`'s work: content demand, which waits
    /// for L(k) of the next free slot. Only the first request after a `fire`
    /// signals the host; later ones ride the pending lane, which the next
    /// `fire` drains.
    pub fn request_frame(&self, lane: Lane) {
        if self.inner.registry.request(lane) {
            self.signal(WakeReason::from_lane(lane));
        }
    }

    /// Ask for an attributed relayout of `id`: content demand, which waits
    /// for L(k) of the next free slot. The layout pass walks `id` up to its
    /// nearest relayout boundary (PERF-07); this is never a full-tree
    /// relayout. Every target is recorded, but only the first Layout request
    /// after a `fire` signals the host.
    pub fn request_layout(&self, id: ElementId) {
        if self.inner.registry.request_layout(id) {
            self.signal(WakeReason::LAYOUT);
        }
    }

    /// The lanes requested and not yet fired: one atomic load. The window
    /// task reads them every iteration, so a pending request is demand even
    /// when the one wake its edge sent was consumed without a `fire`.
    pub(crate) fn requested_lanes(&self) -> FrameDemand {
        self.inner.registry.requested_lanes()
    }

    /// Attach the window's dirty registry, which `fire` marks with every
    /// fired registration's target on its lane.
    pub(crate) fn attach_dirty_registry(&self, registry: &Arc<DirtyRegistry>) {
        *self.inner.marks.lock() = Arc::downgrade(registry);
    }

    fn mark_targets(&self, fired: &FiredDemand) {
        if fired.paint_targets.is_empty()
            && fired.layout_targets.is_empty()
            && fired.rebuild_targets.is_empty()
        {
            return;
        }
        let Some(registry) = self.inner.marks.lock().upgrade() else {
            return;
        };
        for &id in &fired.rebuild_targets {
            registry.mark_lane(id, Lane::Rebuild);
        }
        for &id in &fired.layout_targets {
            registry.mark_lane(id, Lane::Layout);
        }
        for &id in &fired.paint_targets {
            registry.mark_lane(id, Lane::Paint);
        }
    }

    /// Wake the host without demand: a registration was added, resumed or
    /// re-timed, or the dirty registry went dirty. The window task re-reads
    /// `next_wake` and the pending marks when it takes the `STATE` bit.
    pub(crate) fn wake(&self) {
        self.signal(WakeReason::STATE);
    }

    /// The binding's one wake site: set `reason` in the window's `WakeSlot`.
    /// Lane requests reach it only on their clear-to-pending edge, and
    /// nothing here re-arms a frame (KUI v2 V1).
    fn signal(&self, reason: WakeReason) {
        self.inner.registry.resume_reclaim();
        self.inner.wake.signal(reason);
    }

    /// The binding's clock.
    #[inline]
    pub fn clock(&self) -> &Arc<dyn AnimationClock> {
        &self.inner.clock
    }

    /// Registrations the registry holds, including dropped ones that no
    /// host pass has swept yet.
    #[cfg(test)]
    pub(crate) fn registration_cell_count(&self) -> usize {
        self.inner.registry.cell_count()
    }

    /// Test pump: fire the slot that begins at `begin` for a key window, in
    /// a frame that starts at `begin`.
    #[cfg(test)]
    pub(crate) fn fire_at(&self, begin: Instant) -> FiredDemand {
        self.fire_mid_slot(begin, begin)
    }

    /// Test pump: fire the slot that begins at `begin` for a key window, in
    /// a frame that starts at `now`, later in the slot (a pointer event or a
    /// registration deadline produced it).
    #[cfg(test)]
    pub(crate) fn fire_mid_slot(&self, begin: Instant, now: Instant) -> FiredDemand {
        let period = std::time::Duration::from_micros(8_333);
        let slot = self.inner.current_frame.lock().slot.max(
            u64::try_from(
                begin
                    .saturating_duration_since(self.inner.test_epoch)
                    .as_nanos()
                    / period.as_nanos(),
            )
            .unwrap(),
        );
        self.fire(
            &FrameInfo {
                now,
                ..frame_info_at(slot, begin, period, FrameKind::Animation)
            },
            &FOREGROUND,
        )
    }
}

#[cfg(test)]
mod tests;
