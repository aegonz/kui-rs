//! Per-window frame scheduling and ticker registry.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::animation::AnimationClock;
use crate::frame::{Activity, ActivityState, ControlFlow, FOREGROUND, FrameInfo, FrameKind, Lane};
use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;

use super::frame_registry::{FiredDemand, FrameRegistry, RegistrationStats, frame_info_at};
use super::registration::FrameRegistration;

use super::ticker::{
    AutoStopPredicate, SharedTickerId, TickerBuilder, TickerCallback, TickerId, TickerProvider,
};

/// Default frame interval used until the host reports a real presentation
/// cadence. ~60 Hz.
pub(crate) const DEFAULT_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Floor on the frame interval. `frame_interval` is a display-property
/// hint seeded once at window-create from the monitor's reported refresh
/// rate; values below this floor (under 1 ms) are nonsensical and
/// indicate a corrupt seed. The previous `MAX_FRAME_INTERVAL = 32 ms`
/// ceiling was deleted alongside the measurement-feedback loop in Phase 1
/// — without that feedback path there's nothing to clamp from.
pub(crate) const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(1);

/// Explicit phase of the in-flight frame.
///
/// Mirrors Flutter's `SchedulerPhase` enum (see `scheduler/binding.dart`).
/// Phase boundaries are asserted by the binding so a callback that runs
/// in the wrong phase (e.g. a transient callback that mutates layout
/// during paint) surfaces as a debug-assert rather than a subtle data
/// race.
///
/// Order: `Idle` → `TransientCallbacks` → `Idle` → `PersistentCallbacks`
/// → `Idle` → `PostFrameCallbacks` → `Idle`. The `Idle` between phases
/// is intentional — each phase is a self-contained span the host opens
/// and closes explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SchedulerPhase {
    /// No frame in flight. The host is blocked on the event channel,
    /// or between phases of a frame. Transitions from any other phase
    /// back to `Idle` are how each phase concludes.
    Idle = 0,
    /// Transient callbacks span: tickers and persistents run here.
    /// Cheap work; runs first in a frame so it can mark state dirty
    /// that the persistent phase observes.
    TransientCallbacks = 1,
    /// Persistent callbacks span: the host's render pipeline
    /// (rebuild → layout → paint → present) runs between
    /// `begin_draw_phase` and `end_draw_phase`. The heavy work of a
    /// frame.
    PersistentCallbacks = 2,
    /// Post-frame callbacks span: one-shot callbacks scheduled via
    /// `add_post_frame` drain here. Runs last so callbacks observe a
    /// fully-settled frame (geometry final, primitives presented).
    PostFrameCallbacks = 3,
}

impl SchedulerPhase {
    #[inline]
    const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::TransientCallbacks,
            2 => Self::PersistentCallbacks,
            3 => Self::PostFrameCallbacks,
            _ => Self::Idle,
        }
    }
}

/// Internal record for an active ticker.
pub(crate) struct TickerEntry {
    /// Caller-supplied callback invoked once per frame while active.
    pub(crate) on_tick: TickerCallback,
    /// Epoch for elapsed reporting, anchored lazily (Flutter ticker
    /// semantics): `None` from registration until the ticker's first fire
    /// stamps it with that frame's timestamp, so the first tick reports
    /// zero elapsed. Eagerly stamping `current_frame_time` at registration
    /// would inherit the stale stamp of the last pre-idle frame whenever
    /// `start()` runs between frames (event handler, async task), making
    /// the first tick report `elapsed ≈ idle gap` and completing bounded
    /// animations instantly. Subsequent ticks report
    /// `elapsed = current_frame_time - started_at`. A stopped ticker's
    /// entry is removed outright, so a restart re-anchors via a fresh
    /// `None` entry.
    pub(crate) started_at: Option<Instant>,
    /// Whether this ticker should force a layout pass on the frames it fires.
    /// `true` for transitions that move geometry (size, position); `false`
    /// for render-only animations (opacity, colour) that the binding's
    /// caller may safely skip a layout pass for.
    pub(crate) schedules_layout: bool,
    /// Minimum gap between fires. `Duration::ZERO` means "every frame";
    /// non-zero is used by tickers like the caret blink that only need to
    /// fire on a coarse cadence regardless of host vsync.
    pub(crate) min_interval: Duration,
    /// Last frame this ticker actually fired its callback. Combined with
    /// `min_interval` to throttle.
    pub(crate) last_fired: Option<Instant>,
    /// `true` when the ticker is a continuous source (caret blink,
    /// indeterminate spinner) that never reaches a "settled" state on its
    /// own. Used by test harnesses to decide whether to treat the ticker as
    /// blocking idle. `false` for bounded transitions (opacity fades,
    /// implicit animations) that complete after a finite duration.
    pub(crate) is_continuous: bool,
    /// Diagnostic label set via [`TickerBuilder::label`] (a public builder
    /// API). Retained as a stored field so the builder contract is
    /// unchanged; no longer read internally since the re-arm diagnostic log
    /// was removed.
    #[allow(dead_code)]
    pub(crate) label: Option<&'static str>,
    /// Shared with the [`super::ticker::Ticker`] handle. The binding
    /// clears this to `None` immediately after observing
    /// `auto_stop_when` fire, so the handle's `is_active()` reflects the
    /// self-stop without waiting for a manual `stop()` call.
    pub(crate) id_slot: SharedTickerId,
    /// Optional "should this ticker still be running?" predicate set
    /// via [`TickerBuilder::auto_stop_when`]. Evaluated by
    /// [`SchedulerBinding::fire_tickers`] after each callback fire;
    /// returning `false` triggers self-unregistration plus an `id_slot`
    /// clear. `None` means "never self-stop".
    pub(crate) auto_stop_when: Option<AutoStopPredicate>,
}

/// Handle returned by [`SchedulerBinding::add_persistent`]. Dropping the
/// handle unregisters the callback at the next frame boundary.
pub struct PersistentHandle {
    binding: Arc<SchedulerBinding>,
    id: u64,
}

impl Drop for PersistentHandle {
    fn drop(&mut self) {
        self.binding.remove_persistent(self.id);
    }
}

/// Per-window scheduler. Cloneable as `Arc<SchedulerBinding>` so the
/// container, the ticker provider, and any callbacks can hold it.
pub struct SchedulerBinding {
    inner: SchedulerInner,
}

struct SchedulerInner {
    /// Source of time. In production this is [`SystemAnimationClock`]; tests
    /// inject [`FakeAnimationClock`] so `current_frame_time` and ticker
    /// `started_at` stamps share the same clock.
    clock: Arc<dyn AnimationClock>,
    /// Channel used to ask the host to produce another frame. The host is
    /// either `window_task::render_frame` (production) or a no-op recipient
    /// in test harnesses that pump synchronously.
    redraw_tx: mpsc::Sender<()>,
    /// Frame timestamp captured at the start of the in-flight frame. Read
    /// by build/layout/render contexts via [`SchedulerBinding::current_frame_time`].
    current_frame_time: Mutex<Instant>,
    /// Whether a frame has been requested but not yet completed.
    has_scheduled_frame: AtomicBool,
    /// Current frame phase. Stored as `AtomicU8` so the binding can
    /// assert phase invariants from any thread, but in practice the
    /// host drives transitions from a single tokio task. Values come
    /// from [`SchedulerPhase::as_u8`] / [`SchedulerPhase::from_u8`].
    phase: AtomicU8,
    /// Frame cadence advertised by the host (refreshed from observed
    /// presentation deltas in production; defaults to ~60 Hz).
    frame_interval: Mutex<Duration>,
    /// Active ticker registry, keyed by stable id for deterministic
    /// iteration. Tickers register here via [`SchedulerBinding::register_ticker`]
    /// and unregister via [`SchedulerBinding::unregister_ticker`].
    tickers: Mutex<BTreeMap<TickerId, TickerEntry>>,
    /// Subset of active ticker ids that requested layout. Cached to keep
    /// `layout_affecting_count` cheap and to drive the
    /// `binding-drives-needs_layout` invariant in
    /// `handle_post_frame_callbacks`.
    layout_affecting: Mutex<usize>,
    /// Monotonic id source for tickers. Wraps around `u64::MAX` is unreachable
    /// for any realistic process lifetime.
    next_ticker_id: AtomicU64,
    /// Persistent callbacks run after the ticker phase on every frame.
    /// Used by the render pipeline binding hook in higher layers.
    persistents: Mutex<BTreeMap<u64, PersistentCallback>>,
    next_persistent_id: AtomicU64,
    /// Post-frame callbacks run once at the end of the current frame and
    /// then dropped. Used by code that wants to "do X after the current
    /// frame settles" without spawning a task.
    post_frame: Mutex<Vec<PostFrameCallback>>,
    /// Signal raised by a wall-clock timer task (scrollbar idle fade)
    /// or post-frame callback that needs the next layout pass to run,
    /// even though no ticker is currently active. Consumed exactly once
    /// by [`SchedulerBinding::take_pending_layout`]; the container reads
    /// it alongside `layout_affecting_count` to decide whether `layout()`
    /// can early-exit.
    ///
    /// Used by event-shaped timers like the scrollbar idle-fade FSM:
    /// when the 700 ms tokio sleep elapses, the task sets a shared-state
    /// flag and calls `request_layout_pass`, so the next layout pass
    /// reads the flag and starts the fade-out animator. Without this
    /// signal the callback would have no way to drive a layout pass
    /// since no ticker is active during the idle wait.
    pending_layout: AtomicBool,
    /// Latched by every *external* [`SchedulerBinding::schedule_frame`]
    /// call (caret-blink timers, context-menu opens, async notifies,
    /// `add_post_frame`, ticker registration) and consumed once per
    /// produced frame by the host's clean-frame gate (audit C6). Such
    /// callers' work is not always visible to the dirty registry, so an
    /// external request must force the frame to render. The post-frame
    /// ticker re-arm deliberately bypasses this latch — ticker effects
    /// ARE gate-visible (dirty registry / layout-affecting count), so
    /// re-arm wakes on a clean tree are the one case the gate may skip.
    external_frame_request: AtomicBool,
    /// Typed frame registrations (KUI v2, ADR-047 rule 2).
    registry: FrameRegistry,
    /// The last `FiredDemand` handed back through `recycle`. The next `fire`
    /// reuses it, so steady-state firing allocates nothing (PERF-41).
    spare: Mutex<Option<FiredDemand>>,
    /// The window's dirty registry, marked with each firing's targets. The
    /// link is weak because the registry holds this binding through its
    /// redraw signal.
    marks: Mutex<Weak<DirtyRegistry>>,
}

/// Boxed per-frame callback invoked from [`SchedulerBinding::add_persistent`].
type PersistentCallback = Box<dyn FnMut(Instant) + Send>;

/// One-shot callback queued via [`SchedulerBinding::add_post_frame`].
type PostFrameCallback = Box<dyn FnOnce(Instant) + Send>;

impl SchedulerBinding {
    /// Construct a new binding that uses `clock` as its time source and
    /// `redraw_tx` to wake the host when a new frame is needed.
    pub fn new(clock: Arc<dyn AnimationClock>, redraw_tx: mpsc::Sender<()>) -> Arc<Self> {
        let now = clock.now();
        Arc::new(Self {
            inner: SchedulerInner {
                clock,
                redraw_tx,
                current_frame_time: Mutex::new(now),
                has_scheduled_frame: AtomicBool::new(false),
                phase: AtomicU8::new(SchedulerPhase::Idle.as_u8()),
                frame_interval: Mutex::new(DEFAULT_FRAME_INTERVAL),
                tickers: Mutex::new(BTreeMap::new()),
                layout_affecting: Mutex::new(0),
                next_ticker_id: AtomicU64::new(1),
                persistents: Mutex::new(BTreeMap::new()),
                next_persistent_id: AtomicU64::new(1),
                post_frame: Mutex::new(Vec::new()),
                pending_layout: AtomicBool::new(false),
                external_frame_request: AtomicBool::new(false),
                registry: FrameRegistry::new(now),
                spare: Mutex::new(None),
                marks: Mutex::new(Weak::new()),
            },
        })
    }

    /// Stable timestamp for the frame currently being processed. Reads from
    /// the snapshot written by [`Self::handle_begin_frame`]; between frames
    /// returns the previous frame's timestamp (or the binding's construction
    /// time before the first frame).
    #[inline]
    pub fn current_frame_time(&self) -> Instant {
        *self.inner.current_frame_time.lock()
    }

    /// Whether the host should produce another frame. `true` when any
    /// ticker is active or when an explicit `schedule_frame()` has not yet
    /// been satisfied by a `handle_begin_frame` /
    /// `handle_post_frame_callbacks` cycle.
    #[inline]
    pub fn has_scheduled_frame(&self) -> bool {
        self.inner.has_scheduled_frame.load(Ordering::Acquire)
    }

    /// Produce a [`RedrawSignal`](super::RedrawSignal) handle for this
    /// binding. Callers that only need "ask for a frame" use the signal;
    /// callers that need ticker registration or post-frame callbacks
    /// continue to hold the binding directly.
    #[inline]
    pub fn redraw_signal(self: &Arc<Self>) -> super::RedrawSignal {
        super::RedrawSignal::from_scheduler(self.clone())
    }

    /// Register `f` to run on frames while the returned handle lives.
    ///
    /// `lane` names the work a firing needs, and `activity` says how the
    /// window's activity policy treats it (ADR-047 rule 2). Neither has a
    /// default. When `target` is `Some`, every firing reports that node as a
    /// `lane` target in the slot's [`FiredDemand`], and `fire` marks it on the
    /// window's dirty registry for `lane`'s work. Registering only wakes the
    /// host; a firing is demand.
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

    /// Fire this slot's due registrations and drain its lane requests.
    ///
    /// The returned [`FiredDemand`] is the slot's demand; empty means a clean
    /// slot. `fire` stamps `info.begin` as the current frame time, and marks
    /// every target on the attached dirty registry for its lane's work once
    /// the registry's locks are released. Hand the value back with
    /// [`Self::recycle`].
    pub fn fire(&self, info: &FrameInfo, activity: &ActivityState) -> FiredDemand {
        *self.inner.current_frame_time.lock() = info.begin;
        self.inner
            .has_scheduled_frame
            .store(false, Ordering::Release);
        // Transitional (deleted with the ticker surface, demand-api Task 20):
        // tickers that have not migrated yet still fire on every produce
        // attempt.
        self.fire_tickers(info.begin);
        self.fire_persistents(info.begin);
        let legacy = self.inner.tickers.lock().len();
        let mut fired = self.inner.spare.lock().take().unwrap_or_default();
        fired.clear();
        let active = self.inner.registry.fire(info, activity, &mut fired);
        self.mark_targets(&fired);
        crate::metrics::metrics().set_active_controllers((legacy + active) as u64);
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

    /// Request the host produce another frame. Pings the redraw channel and
    /// flips the `has_scheduled_frame` flag. Idempotent — repeated calls
    /// inside the same frame coalesce.
    ///
    /// Every call through here also latches the external-frame-request
    /// flag (audit C6): this is the public "something needs a frame"
    /// entry, and its callers' work (caret-blink alpha, context-menu
    /// state, …) is not always visible to the dirty registry — the
    /// host's clean-frame gate must not skip the requested frame. The
    /// scheduler-internal ticker re-arm uses
    /// [`Self::schedule_tick_frame`] instead, which skips the latch.
    pub fn schedule_frame(&self) {
        self.inner
            .external_frame_request
            .store(true, Ordering::Release);
        self.schedule_tick_frame();
    }

    /// Coalesced redraw ping WITHOUT the external-request latch. Used by
    /// the post-frame ticker re-arm only: a re-arm wake exists purely to
    /// fire due tickers, whose effects the clean-frame gate already
    /// observes (dirty registry, layout-affecting count, pending-layout
    /// signal) — so a re-arm that produces no observable work may be
    /// skipped (ADR-031 / audit C6).
    fn schedule_tick_frame(&self) {
        if !self.inner.has_scheduled_frame.swap(true, Ordering::AcqRel) {
            // `try_send` because the redraw channel is bounded and the host
            // only needs one wake — if the channel is full a frame is
            // already pending.
            //
            // Only the first arm within a frame reaches here (the swap
            // coalesces the rest), so this trace fires at most once per
            // frame regardless of how many callers requested a redraw.
            let _ = self.inner.redraw_tx.try_send(());
        }
    }

    /// Wake the host without demand, coalesced per frame: the host runs a
    /// produce attempt and fires what is due. The wake never latches the
    /// external frame request, so on its own it never forces a frame through
    /// the host's clean-frame gate.
    pub(crate) fn wake(&self) {
        self.schedule_tick_frame();
    }

    /// Consume the external-frame-request latch (audit C6). Called once
    /// per produced frame by the host's clean-frame gate; `true` means
    /// some external caller asked for this frame and it must render
    /// regardless of registry state.
    pub fn take_external_frame_request(&self) -> bool {
        self.inner
            .external_frame_request
            .swap(false, Ordering::AcqRel)
    }

    /// Non-consuming peek of the pending-layout signal (audit C6). The
    /// clean-frame gate probes this WITHOUT consuming — the consuming
    /// read ([`Self::take_pending_layout`]) belongs to
    /// `ViewContainer::layout`, which runs only if the frame renders.
    #[inline]
    pub fn has_pending_layout(&self) -> bool {
        self.inner.pending_layout.load(Ordering::Acquire)
    }

    /// Returns the host's current frame cadence (defaults to ~60 Hz).
    #[inline]
    pub fn frame_interval(&self) -> Duration {
        *self.inner.frame_interval.lock()
    }

    /// Seed the frame cadence hint from the monitor's reported refresh
    /// rate. Intended to be called **once** at window-create time;
    /// re-calling after that is a smell — host pacing was removed from
    /// the render loop in Phase 1 precisely because measurement feedback
    /// poisoned this value.
    ///
    /// Values below [`MIN_FRAME_INTERVAL`] fail a debug-assert (corrupt
    /// monitor seed). There is no upper clamp: a 30 Hz monitor would
    /// legitimately seed ~33 ms; pre-Phase-1 the bogus 32 ms ceiling
    /// locked the app at exactly 30 FPS even on 60 Hz displays.
    pub fn set_frame_interval(&self, interval: Duration) {
        debug_assert!(
            interval >= MIN_FRAME_INTERVAL,
            "frame_interval seed {interval:?} is below floor {MIN_FRAME_INTERVAL:?} — corrupt monitor refresh-rate report?",
        );
        *self.inner.frame_interval.lock() = interval.max(MIN_FRAME_INTERVAL);
    }

    /// Registered legacy tickers (active + paused), plus the typed frame
    /// registrations that fire next slot.
    ///
    /// Transitional: the fold keeps counter assertions meaningful while sites
    /// migrate. Paused, parked and policy-paused registrations do not count.
    #[inline]
    pub fn transient_callback_count(&self) -> usize {
        let legacy = self.inner.tickers.lock().len();
        legacy + self.registration_stats().firing()
    }

    /// Subset of [`Self::transient_callback_count`] that requested a layout
    /// pass on the frames they fire. Drives the `needs_layout` decision in
    /// `handle_post_frame_callbacks`.
    #[inline]
    pub fn layout_affecting_count(&self) -> usize {
        *self.inner.layout_affecting.lock()
    }

    /// Register a persistent per-frame callback. Returns a handle whose
    /// drop unregisters the callback.
    pub fn add_persistent(
        self: &Arc<Self>,
        f: impl FnMut(Instant) + Send + 'static,
    ) -> PersistentHandle {
        let id = self
            .inner
            .next_persistent_id
            .fetch_add(1, Ordering::Relaxed);
        self.inner.persistents.lock().insert(id, Box::new(f));
        PersistentHandle {
            binding: Arc::clone(self),
            id,
        }
    }

    /// Schedule a one-shot callback to fire at the end of the current
    /// frame. Used by view code that wants to react "after the current
    /// frame settles" without spawning an async task.
    pub fn add_post_frame(&self, f: impl FnOnce(Instant) + Send + 'static) {
        self.inner.post_frame.lock().push(Box::new(f));
        self.schedule_frame();
    }

    /// Raise a one-shot "the next layout pass must run" signal. Used by
    /// scheduled callbacks that mutate shared state which a future
    /// layout pass needs to observe — for example, the scrollbar
    /// idle-fade recurring sets a `shared.idle_fade_pending` flag and
    /// then calls this so the container's `layout()` does not early
    /// exit. Pings `schedule_frame()` so the host produces a frame to
    /// run the layout pass on.
    ///
    /// The signal is consumed exactly once by
    /// [`Self::take_pending_layout`], which the container's
    /// `layout()` calls at the top of each frame alongside its
    /// `layout_affecting_count` / `active_layout_count` triggers.
    pub fn request_layout_pass(&self) {
        self.inner.pending_layout.store(true, Ordering::Release);
        self.schedule_frame();
    }

    /// Consume the pending-layout signal raised by
    /// [`Self::request_layout_pass`]. Returns `true` exactly once per
    /// raise. Called by `ViewContainer::layout` at the top of each
    /// frame.
    #[inline]
    pub fn take_pending_layout(&self) -> bool {
        self.inner.pending_layout.swap(false, Ordering::AcqRel)
    }

    /// Current phase of the in-flight frame. `Idle` between phases and
    /// when no frame is being processed.
    #[inline]
    pub fn phase(&self) -> SchedulerPhase {
        SchedulerPhase::from_u8(self.inner.phase.load(Ordering::Acquire))
    }

    /// Assert + transition phase. Used at every phase boundary so an
    /// out-of-order call (e.g. `begin_draw_phase` while still in the
    /// transient phase) surfaces as a debug-assert. Returns the previous
    /// phase for diagnostic logging.
    #[inline]
    fn transition_phase(&self, expected: SchedulerPhase, next: SchedulerPhase) {
        let prev = self.inner.phase.swap(next.as_u8(), Ordering::AcqRel);
        debug_assert_eq!(
            SchedulerPhase::from_u8(prev),
            expected,
            "SchedulerBinding phase transition: expected {expected:?} when entering {next:?}, was {:?}",
            SchedulerPhase::from_u8(prev),
        );
    }

    /// Enter the transient-callbacks phase. Stamps `current_frame_time`
    /// and fires every active ticker, persistent callback and due frame
    /// registration through [`Self::fire`], for a key window. Returns
    /// with phase reset to `Idle` so the host can subsequently enter
    /// the persistent phase.
    ///
    /// Transitional: `fire` marks the fired targets on the dirty registry,
    /// but the [`FiredDemand`] is then recycled unread, so the fired lanes and
    /// the drained untargeted lane requests are dropped here until the host
    /// calls `fire` itself (demand-api Task 6).
    ///
    /// Called exactly once per frame by the host
    /// (`WindowTask::render_frame` in production, `Harness::pump` in
    /// tests). The host is then responsible for entering the persistent
    /// phase (`begin_draw_phase` / `end_draw_phase`) before draining
    /// post-frame callbacks via [`Self::handle_post_frame_callbacks`].
    pub fn handle_begin_frame(&self, frame_time: Instant) {
        self.transition_phase(SchedulerPhase::Idle, SchedulerPhase::TransientCallbacks);
        // Transitional (deleted with the ticker surface, demand-api Task 20):
        // the legacy entry point runs `fire`, which also fires the tickers.
        let fired = self.fire(
            &frame_info_at(0, frame_time, self.frame_interval(), FrameKind::Animation),
            &FOREGROUND,
        );
        self.recycle(fired);
        self.transition_phase(SchedulerPhase::TransientCallbacks, SchedulerPhase::Idle);
    }

    /// Open the persistent-callbacks phase. The host calls this right
    /// before running its render pipeline (rebuild → layout → paint →
    /// present). Paired with [`Self::end_draw_phase`].
    ///
    /// Phase 4 will use the persistent-phase span to scope per-element
    /// primitive cache invalidation: code that wants to mark an element
    /// paint-dirty while a frame is being drawn must do so before
    /// `end_draw_phase` returns.
    pub fn begin_draw_phase(&self) {
        self.transition_phase(SchedulerPhase::Idle, SchedulerPhase::PersistentCallbacks);
    }

    /// Close the persistent-callbacks phase. Phase resets to `Idle`.
    pub fn end_draw_phase(&self) {
        self.transition_phase(SchedulerPhase::PersistentCallbacks, SchedulerPhase::Idle);
    }

    /// Run the post-frame-callbacks phase. Drains callbacks scheduled
    /// via [`Self::add_post_frame`] and re-arms `has_scheduled_frame`
    /// only when a ticker is due to fire within the next frame interval.
    ///
    /// Distant work (a throttled caret blink ticker that just fired,
    /// or a wall-clock [`TimerTask`](super::TimerTask) that will wake
    /// far in the future) is reflected by [`Self::next_due_at`] — the
    /// host loop is responsible for sleeping until that time and
    /// waking the binding by calling [`Self::handle_begin_frame`].
    pub fn handle_post_frame_callbacks(&self) {
        self.transition_phase(SchedulerPhase::Idle, SchedulerPhase::PostFrameCallbacks);
        let frame_time = self.current_frame_time();
        // Drain post-frame callbacks (taking the lock briefly).
        let post: Vec<_> = std::mem::take(&mut *self.inner.post_frame.lock());
        let _post_count = post.len();
        for cb in post {
            cb(frame_time);
        }

        let frame_interval = self.frame_interval();
        // Only re-arm when work is due within the next frame; otherwise the
        // host loop uses `next_due_at` to schedule a delayed wake-up.
        // `schedule_tick_frame` (not `schedule_frame`): the re-arm must not
        // latch an external frame request — it is the one wake the host's
        // clean-frame gate may skip when the due tickers produce no
        // observable work (audit C6).
        if let Some(due) = self.next_due_at()
            && due <= frame_time + frame_interval
        {
            self.schedule_tick_frame();
        }
        self.transition_phase(SchedulerPhase::PostFrameCallbacks, SchedulerPhase::Idle);
    }

    /// Earliest time at which a ticker or a frame registration is due to
    /// fire. The host loop uses this to decide how long to sleep between
    /// frames when nothing is immediately due.
    ///
    /// "Due" means `last_fired + min_interval`. A ticker that has never
    /// fired is due immediately — its epoch is anchored lazily on first
    /// fire, so until then it is reported as due at the current frame
    /// stamp. Registrations and lane requests are folded in through
    /// [`Self::next_wake`]. `None` when nothing is pending.
    ///
    /// Wall-clock timer tasks ([`TimerTask`](super::TimerTask)) do
    /// not appear here — their scheduling lives entirely inside tokio's
    /// runtime and the binding never sees them.
    pub fn next_due_at(&self) -> Option<Instant> {
        let frame_time = self.current_frame_time();
        let legacy = self
            .inner
            .tickers
            .lock()
            .values()
            .map(|t| match t.last_fired {
                Some(last) => last + t.min_interval,
                // Never fired: due now. `started_at` is `Some` here only
                // in the unreachable anchored-but-unfired window; honour
                // the anchor if it ever exists.
                None => t.started_at.unwrap_or(frame_time),
            })
            .min();
        // Transitional: registrations join the legacy tickers until the
        // ticker surface is deleted.
        match (legacy, self.next_wake()) {
            (Some(legacy), Some(registered)) => Some(legacy.min(registered)),
            (legacy, registered) => legacy.or(registered),
        }
    }

    /// Register a ticker. Internal entry point called by [`Ticker::start`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_ticker(
        &self,
        on_tick: TickerCallback,
        schedules_layout: bool,
        min_interval: Duration,
        is_continuous: bool,
        label: Option<&'static str>,
        id_slot: SharedTickerId,
        auto_stop_when: Option<AutoStopPredicate>,
    ) -> TickerId {
        let id = TickerId(self.inner.next_ticker_id.fetch_add(1, Ordering::Relaxed));
        let entry = TickerEntry {
            on_tick,
            // Lazily anchored by `fire_tickers` on the first fire — see
            // the field doc on `TickerEntry::started_at`.
            started_at: None,
            schedules_layout,
            min_interval,
            last_fired: None,
            is_continuous,
            label,
            id_slot,
            auto_stop_when,
        };
        self.inner.tickers.lock().insert(id, entry);
        if schedules_layout {
            *self.inner.layout_affecting.lock() += 1;
        }
        self.schedule_frame();
        id
    }

    /// Unregister a ticker. Internal entry point called by [`Ticker::stop`]
    /// and the `Ticker` drop glue.
    pub(super) fn unregister_ticker(&self, id: TickerId) {
        let mut tickers = self.inner.tickers.lock();
        if let Some(entry) = tickers.remove(&id)
            && entry.schedules_layout
        {
            let mut count = self.inner.layout_affecting.lock();
            *count = count.saturating_sub(1);
        }
    }

    /// `true` if at least one bounded (non-continuous) ticker is still
    /// active, or a finite registration fires next slot. Test harnesses use
    /// this to decide whether `pump_until_idle` should keep producing frames.
    pub fn has_bounded_tickers(&self) -> bool {
        let legacy = self.inner.tickers.lock().values().any(|t| !t.is_continuous);
        legacy || self.registration_stats().finite > 0
    }

    fn remove_persistent(&self, id: u64) {
        self.inner.persistents.lock().remove(&id);
    }

    fn fire_tickers(&self, frame_time: Instant) {
        // Snapshot the ids so the callback may register / unregister
        // tickers without invalidating the iteration. We hold the lock to
        // fetch metadata for each id, but release it before invoking the
        // user callback to avoid re-entrant lock acquisition.
        let ids: Vec<TickerId> = self.inner.tickers.lock().keys().copied().collect();
        for id in ids {
            let (started_at, min_interval, last_fired) = {
                let mut tickers = self.inner.tickers.lock();
                let Some(entry) = tickers.get_mut(&id) else {
                    continue;
                };
                // Lazy epoch: the first frame that fires this ticker
                // anchors it, so the first tick reports zero elapsed
                // even when `start()` ran between frames after an idle
                // gap (see `TickerEntry::started_at`).
                let started_at = *entry.started_at.get_or_insert(frame_time);
                (started_at, entry.min_interval, entry.last_fired)
            };
            // Throttle by min_interval. Tickers with `Duration::ZERO` fire
            // every frame; non-zero tickers only fire when at least
            // `min_interval` has elapsed since the previous fire.
            if let Some(last) = last_fired
                && !min_interval.is_zero()
                && frame_time.saturating_duration_since(last) < min_interval
            {
                continue;
            }
            // Compute elapsed before taking the lock so the callback sees a
            // monotonic value even if it re-registers itself.
            let elapsed = frame_time.saturating_duration_since(started_at);
            // Pull the callback out under the lock, invoke it without the
            // lock, then re-insert. This permits the callback to register
            // sibling tickers but not to call back into the same ticker.
            let cb_opt = self.inner.tickers.lock().get_mut(&id).map(|entry| {
                entry.last_fired = Some(frame_time);
                std::mem::replace(
                    &mut entry.on_tick,
                    Box::new(|_| { /* placeholder during callback */ }),
                )
            });
            if let Some(mut cb) = cb_opt {
                crate::metrics::metrics().inc_animator_tick();
                cb(elapsed);
                // Restore the callback if the ticker is still registered;
                // otherwise the callback unregistered itself and there is
                // nothing to restore.
                if let Some(entry) = self.inner.tickers.lock().get_mut(&id) {
                    entry.on_tick = cb;
                }
            }
            // Evaluate the `auto_stop_when` predicate after the callback
            // runs. If the predicate says "stop", self-unregister AND
            // clear the handle's shared id slot so `Ticker::is_active()`
            // immediately reflects the self-stop. Client-owned state decides
            // whether work remains, so no layout-pass polling is required.
            let auto_stop = self
                .inner
                .tickers
                .lock()
                .get(&id)
                .and_then(|e| e.auto_stop_when.as_ref().map(Arc::clone));
            if let Some(pred) = auto_stop
                && pred(frame_time)
            {
                let removed = self.inner.tickers.lock().remove(&id);
                if let Some(entry) = removed {
                    *entry.id_slot.lock() = None;
                    if entry.schedules_layout {
                        let mut count = self.inner.layout_affecting.lock();
                        *count = count.saturating_sub(1);
                    }
                }
            }
        }
        // Reflect the post-pass steady-state population: tickers that
        // self-stopped via `auto_stop_when` are excluded; tickers that
        // registered new siblings inside their callbacks are included.
        let active = self.inner.tickers.lock().len() as u64;
        crate::metrics::metrics().set_active_controllers(active);
    }

    fn fire_persistents(&self, frame_time: Instant) {
        // Same pattern as tickers — snapshot ids, invoke without holding
        // the lock, restore.
        let ids: Vec<u64> = self.inner.persistents.lock().keys().copied().collect();
        for id in ids {
            let cb_opt = self
                .inner
                .persistents
                .lock()
                .get_mut(&id)
                .map(|cb| std::mem::replace(cb, Box::new(|_| {})));
            if let Some(mut cb) = cb_opt {
                cb(frame_time);
                if let Some(slot) = self.inner.persistents.lock().get_mut(&id) {
                    *slot = cb;
                }
            }
        }
    }

    /// Access the binding's clock. Used by tests and rare host code that
    /// needs to sample the same time source the binding does.
    #[inline]
    pub fn clock(&self) -> &Arc<dyn AnimationClock> {
        &self.inner.clock
    }
}

impl TickerProvider for Arc<SchedulerBinding> {
    fn new_ticker(&self, on_tick: TickerCallback) -> TickerBuilder {
        TickerBuilder {
            binding: Arc::clone(self),
            on_tick,
            factory: None,
            // Defaults: safe for the most common case (a bounded
            // transition that may move geometry, ticking every frame).
            schedules_layout: true,
            min_interval: Duration::ZERO,
            is_continuous: false,
            label: None,
            auto_stop_when: None,
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod frame_tests;
