//! Per-window frame scheduling (KUI v2, ADR-047 rule 2).
//!
//! `SchedulerBinding` owns the frame clock, the registry of typed frame
//! registrations and the host wake. The host fires it once per produce
//! attempt with [`SchedulerBinding::fire`]. The returned [`FiredDemand`] is the
//! slot's demand, and by then the binding has marked every fired target on
//! the window's dirty registry. Registering, resuming or requesting only
//! wakes the host; a firing or a lane request is demand.
//!
//! [`SchedulerBinding::end_frame`] is the transitional post-frame re-arm. It
//! is transport, not API, until loop-input's FrameScheduler drives
//! production from the display link.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::animation::AnimationClock;
use crate::frame::{Activity, ActivityState, ControlFlow, FrameInfo, Lane};
#[cfg(test)]
use crate::frame::{FOREGROUND, FrameKind};
use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;

#[cfg(test)]
use super::frame_registry::frame_info_at;
use super::frame_registry::{FiredDemand, FrameRegistry, RegistrationStats};
use super::registration::FrameRegistration;

/// Default frame interval, used until the host reports a real presentation
/// cadence. About 60 Hz.
pub(crate) const DEFAULT_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Floor on the frame interval. The interval is a display-property hint that
/// the monitor's reported refresh rate seeds once, at window creation. A
/// value below 1 ms is nonsensical and indicates a corrupt seed.
pub(crate) const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(1);

/// Per-window scheduler, shared as `Arc<SchedulerBinding>`.
pub struct SchedulerBinding {
    inner: SchedulerInner,
}

struct SchedulerInner {
    /// Source of time. Production uses `SystemAnimationClock`; tests inject
    /// `FakeAnimationClock`.
    clock: Arc<dyn AnimationClock>,
    /// Wakes the host (`WindowTask`'s redraw arm).
    redraw_tx: mpsc::Sender<()>,
    /// The `begin` of the last fired slot, which build, layout and render
    /// read.
    current_frame_time: Mutex<Instant>,
    /// Coalesces host wakes between produce attempts.
    has_scheduled_frame: AtomicBool,
    /// The monitor's nominal refresh interval: a hint, never measured.
    frame_interval: Mutex<Duration>,
    /// Typed frame registrations.
    registry: FrameRegistry,
    /// The last `FiredDemand` handed back through `recycle` (PERF-41).
    spare: Mutex<Option<FiredDemand>>,
    /// The window's dirty registry, marked with each firing's targets. Weak,
    /// because the registry holds this binding through its redraw signal.
    marks: Mutex<Weak<DirtyRegistry>>,
}

impl SchedulerBinding {
    /// Construct a binding that samples `clock` and wakes the host through
    /// `redraw_tx`.
    pub fn new(clock: Arc<dyn AnimationClock>, redraw_tx: mpsc::Sender<()>) -> Arc<Self> {
        let now = clock.now();
        Arc::new(Self {
            inner: SchedulerInner {
                clock,
                redraw_tx,
                current_frame_time: Mutex::new(now),
                has_scheduled_frame: AtomicBool::new(false),
                frame_interval: Mutex::new(DEFAULT_FRAME_INTERVAL),
                registry: FrameRegistry::new(now),
                spare: Mutex::new(None),
                marks: Mutex::new(Weak::new()),
            },
        })
    }

    /// The `begin` of the last fired slot, or the construction time before
    /// the first one.
    #[inline]
    pub fn current_frame_time(&self) -> Instant {
        *self.inner.current_frame_time.lock()
    }

    /// Whether a host wake is pending. The V0 link-slot probe and tests read
    /// it.
    #[cfg(any(test, feature = "metrics"))]
    #[inline]
    pub(crate) fn has_scheduled_frame(&self) -> bool {
        self.inner.has_scheduled_frame.load(Ordering::Acquire)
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
    /// `lane`. Registering only wakes the host; a firing is demand.
    ///
    /// `f` returns [`ControlFlow::Continue`] to fire next slot,
    /// [`ControlFlow::WaitUntil`] to park until an instant, or
    /// [`ControlFlow::Break`] to pause while keeping the closure for `resume`.
    ///
    /// A dropped registration's closure is freed by the next `fire`, and no
    /// `fire` follows the window's teardown. `f` must therefore not own this
    /// binding, directly or through a [`RedrawSignal`](super::RedrawSignal)
    /// or a dirty registry: the binding would own itself and leak. Capture a
    /// `Weak` or shared state instead.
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
        self.wake();
        FrameRegistration::new(cell, Arc::downgrade(self))
    }

    /// Fire this slot's due registrations and drain its lane requests, then
    /// mark every fired target on the attached dirty registry. The returned
    /// [`FiredDemand`] is the slot's demand; empty means a clean slot. Hand
    /// it back with [`Self::recycle`].
    pub fn fire(&self, info: &FrameInfo, activity: &ActivityState) -> FiredDemand {
        *self.inner.current_frame_time.lock() = info.begin;
        self.inner
            .has_scheduled_frame
            .store(false, Ordering::Release);
        let mut fired = self.inner.spare.lock().take().unwrap_or_default();
        fired.clear();
        let active = self.inner.registry.fire(info, activity, &mut fired);
        self.mark_targets(&fired);
        crate::metrics::metrics().set_active_controllers(active as u64);
        fired
    }

    /// Return a [`FiredDemand`] so the next [`Self::fire`] reuses its buffers.
    pub fn recycle(&self, fired: FiredDemand) {
        *self.inner.spare.lock() = Some(fired);
    }

    /// The earliest instant a registration or lane request needs the host.
    /// It is the current frame time for registrations due every slot, and the
    /// deadline for parked ones. `None` when nothing is active: the window is
    /// idle.
    pub fn next_wake(&self) -> Option<Instant> {
        self.inner.registry.next_wake(self.current_frame_time())
    }

    /// This window's registrations by what they do next.
    pub fn registration_stats(&self) -> RegistrationStats {
        self.inner.registry.stats(self.current_frame_time())
    }

    /// Ask for a frame that does `lane`'s work: demand for the next slot.
    /// Repeated requests coalesce into one host wake.
    pub fn request_frame(&self, lane: Lane) {
        self.inner.registry.request(lane);
        self.wake();
    }

    /// Ask for an attributed relayout of `id` next slot. The layout pass walks
    /// `id` up to its nearest relayout boundary (PERF-07); this is never a
    /// full-tree relayout.
    pub fn request_layout(&self, id: ElementId) {
        self.inner.registry.request_layout(id);
        self.wake();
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

    /// Wake the host without demand, coalesced between produce attempts.
    pub(crate) fn wake(&self) {
        if !self.inner.has_scheduled_frame.swap(true, Ordering::AcqRel) {
            // `try_send`: the redraw channel is bounded and the host needs one
            // wake. A full channel already carries one.
            let _ = self.inner.redraw_tx.try_send(());
        }
    }

    /// The transitional post-frame re-arm, which is transport until
    /// loop-input deletes it. It wakes the host when a registration is due
    /// within the next frame interval, so a registration that fires every
    /// slot keeps the V0 pacer producing.
    pub(crate) fn end_frame(&self) {
        let frame_time = self.current_frame_time();
        if let Some(due) = self.next_wake()
            && due <= frame_time + self.frame_interval()
        {
            self.wake();
        }
    }

    /// Whether a lane request is pending: the V0 link-slot demand probe.
    #[cfg(feature = "metrics")]
    pub(crate) fn has_pending_requests(&self) -> bool {
        self.inner.registry.has_requests()
    }

    /// The host's frame cadence hint (default about 60 Hz).
    #[inline]
    pub fn frame_interval(&self) -> Duration {
        *self.inner.frame_interval.lock()
    }

    /// Seed the frame cadence hint from the monitor's reported refresh rate.
    /// This is a one-shot display hint, never a measurement-feedback channel.
    ///
    /// A value below [`MIN_FRAME_INTERVAL`] fails a debug assertion (a corrupt
    /// monitor seed), and release builds lift it to the floor. There is no
    /// upper clamp.
    pub fn set_frame_interval(&self, interval: Duration) {
        debug_assert!(
            interval >= MIN_FRAME_INTERVAL,
            "frame_interval seed {interval:?} is below floor {MIN_FRAME_INTERVAL:?} — corrupt monitor refresh-rate report?",
        );
        *self.inner.frame_interval.lock() = interval.max(MIN_FRAME_INTERVAL);
    }

    /// The binding's clock.
    #[inline]
    pub fn clock(&self) -> &Arc<dyn AnimationClock> {
        &self.inner.clock
    }

    /// Registrations the registry holds, including dropped ones that no
    /// `fire` has swept yet.
    #[cfg(test)]
    pub(crate) fn registration_cell_count(&self) -> usize {
        self.inner.registry.cell_count()
    }

    /// Test pump: fire the slot that begins at `begin` for a key window.
    #[cfg(test)]
    pub(crate) fn fire_at(&self, begin: Instant) -> FiredDemand {
        self.fire(
            &frame_info_at(0, begin, self.frame_interval(), FrameKind::Animation),
            &FOREGROUND,
        )
    }
}

#[cfg(test)]
mod tests;
