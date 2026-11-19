//! One production step of a window's frame loop (KUI v2 V1, Q06 cut 1).
//!
//! `FrameStep` owns everything a produced frame touches: the view container,
//! the render-thread handle, staged geometry and damage riders,
//! and the per-frame instrumentation. The window task's loop decides WHEN a
//! frame runs (a `kui_frame::FrameScheduler` `Produce`); [`FrameStep::run`]
//! does the WHAT, in order: fire lanes → clean check → apply geometry →
//! rebuild → layout → host sync → record → publish → accessibility →
//! deferred work. The step runs under a work budget (FW1'): what rebuild,
//! layout and the accessibility build cannot fit is deferred, and each
//! deferral re-arms demand.
//!
//! Headless, the step publishes into a [`CaptureSink`] instead of a render
//! thread (`FrameStep::headless`, feature `testing`), and
//! `kui::app::testing::HeadlessLoop` runs it under the window's scheduler
//! on a manual clock. kui-test's `Harness` runs on that loop; suites still
//! marked `legacy_pump()` hand-mirror this order (`Harness::pump_timed`)
//! until the test-harness plan's HA6 deletes it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::vsync::rate::NATIVE_PERIOD_PRECISION_DIVISOR;
use kui_frame::{
    ActivityState, Clock, FrameDemand, FrameKind, LATCH_RESERVE, Lane, Produce, StageBudgets,
};
use winit::window::CursorGrabMode;

use crate::component::EventTimestamp;
use crate::damage::FullDamageReason;
use crate::event::wake_queue::HostSendError;
use crate::event::{AppCommand, AppCommandTx, WindowGeometry};
use crate::frame::{DeferredWork, WorkBudget};
use crate::layout::{Rect, Size};
use crate::render::PendingWindowGeometry;
use crate::scene::SceneId;
use crate::style::Color;
use crate::view_host::{FocusedTextInput, ViewContainer};
use crate::window::WindowSessionId;

#[cfg(feature = "testing")]
use super::frame_mailbox::FrameMailbox;
use super::host_calls::{HostCallCell, HostCalls, ImeArea};
use super::render_thread::RenderThread;
#[cfg(feature = "testing")]
use crate::render::FrameSnapshot;

/// Where a step publishes its frames (test-spine map D1 (a)).
///
/// `Render` is the window's render thread. `Capture` (`testing`) keeps the
/// frame on the producing thread: [`FrameStep::headless`] builds it, and
/// whoever drives the step reads the frame back from it. Without
/// `testing` the enum has one variant, so each match is the render
/// thread's call. Crate-private because `RenderThread` is.
#[allow(
    clippy::large_enum_variant,
    reason = "a step holds one publisher for its life, built once and never moved per \
              frame; a boxed capture would add a pointer chase to every captured frame"
)]
pub(crate) enum FramePublisher {
    /// The window's render thread (production and `LoopHarness`).
    Render(RenderThread),
    /// A headless capture (`testing`).
    #[cfg(feature = "testing")]
    Capture(CaptureSink),
}

/// A headless frame consumer (`testing`; map D1 (a)).
///
/// It publishes through a `FrameMailbox` of its own, as the render
/// thread's producer handle does, and takes the frame at once, as a render
/// thread with no backlog would, so publication accounting, the rider fold
/// and the shell pool run production code. It keeps the newest frame,
/// riders included, and recycles the one before it, so two snapshots
/// circulate once the pool holds one. With `metrics` it commits each
/// frame's FrameTimings record as `Submitted` when it takes it, with no
/// render stamps: nothing renders or presents a captured frame. It also
/// ends the frame's publication in the process-wide collector as a present
/// submission with no latency sample: the collector counts every
/// publication as overwritten, submitted, failed or in flight, and a
/// captured frame counted as none of them would stay in flight for good.
/// So `present_submission_count` counts captured frames too.
#[cfg(feature = "testing")]
#[derive(Default)]
pub struct CaptureSink {
    mailbox: FrameMailbox,
    latest: Option<FrameSnapshot>,
    published: u64,
    #[cfg(feature = "metrics")]
    timings: Option<Arc<crate::metrics::WindowTimings>>,
}

#[cfg(feature = "testing")]
impl CaptureSink {
    /// A sink that commits each frame's FrameTimings record into `timings`.
    #[cfg(feature = "metrics")]
    pub(crate) fn observing(timings: Arc<crate::metrics::WindowTimings>) -> Self {
        Self {
            timings: Some(timings),
            ..Self::default()
        }
    }

    /// The newest frame published, riders included; `None` before the first.
    #[must_use]
    pub const fn latest(&self) -> Option<&FrameSnapshot> {
        self.latest.as_ref()
    }

    /// How many frames were published into the sink.
    #[must_use]
    pub const fn published(&self) -> u64 {
        self.published
    }

    /// A recycled shell for the next recording, if one is pooled.
    pub(crate) fn take_shell(&self) -> Option<FrameSnapshot> {
        self.mailbox.take_shell()
    }

    /// Publish `snapshot` and take it, as `RenderThread::publish` and a
    /// render thread with no backlog would.
    pub(crate) fn publish(&mut self, snapshot: FrameSnapshot) {
        #[cfg(feature = "metrics")]
        let snapshot = {
            let mut snapshot = snapshot;
            let published_at = Instant::now();
            snapshot.published_at = Some(published_at);
            snapshot
                .timings
                .set_stamp(kui_frame::timings::FrameStage::Published, published_at);
            snapshot
        };
        match self.mailbox.publish(snapshot, crate::metrics::metrics()) {
            Ok(None) => {}
            Ok(Some(_)) => unreachable!("a capture sink takes every frame it publishes"),
            Err(_) => unreachable!("a capture sink never shuts its mailbox down"),
        }
        #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
        let mut taken = self
            .mailbox
            .take_latest()
            .expect("the frame just published is pending");
        #[cfg(feature = "metrics")]
        self.commit(&mut taken);
        self.published += 1;
        if let Some(spent) = self.latest.replace(taken) {
            self.recycle(spent);
        }
    }

    /// The terminal accounting a submitted frame gets on the render thread.
    #[cfg(feature = "metrics")]
    fn commit(&self, snapshot: &mut FrameSnapshot) {
        crate::metrics::metrics().record_present_submission(None, None);
        if let Some(timings) = &self.timings {
            let mut record = snapshot.timings;
            record.frame_id = snapshot.frame_id;
            record.outcome = kui_frame::timings::FrameOutcome::Submitted;
            timings.note_slot_outcome(kui_frame::SlotOutcome::Produced);
            let _ = timings.commit_frame_amending(record, &[], &snapshot.latch_carry);
        }
        snapshot.timings = kui_frame::timings::FrameTimings::default();
        snapshot.latch_carry = kui_frame::timings::LatchCarry::default();
    }

    /// Clean a spent frame as the render loop cleans a consumed shell, and
    /// pool it.
    fn recycle(&self, mut spent: FrameSnapshot) {
        spent.pending_geometry = None;
        spent.present_mode = None;
        spent.force_full_damage = None;
        spent.background = None;
        #[cfg(feature = "metrics")]
        {
            spent.published_at = None;
        }
        self.mailbox.recycle_shell(spent);
    }
}

/// What one [`FrameStep::run`] did.
#[derive(Clone, Copy, Debug)]
pub enum StepOutcome {
    /// A frame was recorded and published to the render thread.
    Published {
        /// The published snapshot's frame id.
        frame_id: u64,
        /// Stage cost `u`: the step's own time on the loop's clock.
        ui: Duration,
    },
    /// Nothing fired and nothing was pending: no record, no publish.
    Clean,
}

/// What a [`FrameStep`] is built from.
///
/// Only kui builds one (the window task, and the `testing` loop harness): the
/// publisher and the command sender are crate-internal, so the fields are
/// `pub(crate)`.
pub struct FrameStepParts {
    /// The app-facing session id.
    pub(crate) session_id: WindowSessionId,
    /// The window's host-call cell; the host takes what the step writes
    /// into it.
    pub(crate) host_calls: Arc<HostCallCell>,
    /// Where frames go: the render thread, or a headless capture.
    pub(crate) publisher: FramePublisher,
    /// The window's view container.
    pub(crate) container: ViewContainer,
    /// Main-thread commands (accessibility updates, session state).
    pub(crate) command_tx: AppCommandTx,
    /// The window's initial logical size.
    pub(crate) size: Size,
    /// The loop's clock. The step reads it after publish for `u`, and the
    /// work budget reads it (FW1').
    pub(crate) clock: Arc<dyn Clock>,
    /// The window's FrameTimings hub.
    #[cfg(feature = "metrics")]
    pub(crate) timings: Arc<crate::metrics::WindowTimings>,
}

/// One production step of a window. See the module docs.
pub struct FrameStep {
    pub(super) session_id: WindowSessionId,
    /// Cursor, pointer-grab and IME calls for the host. A write never
    /// waits for the main thread.
    host_calls: Arc<HostCallCell>,
    /// Where frames go. In production, the producer handle to the render
    /// thread, which owns the GPU surface, swap chain, renderer and damage
    /// state: the UI thread never touches the surface.
    pub(super) publisher: FramePublisher,
    /// Component tree, reconciler and overlay manager.
    pub(super) container: ViewContainer,
    command_tx: AppCommandTx,
    /// Current logical size.
    pub(super) size: Size,
    /// Current scale factor (HiDPI).
    pub(super) scale_factor: f64,
    /// Staged geometry: multiple geometry events coalesce into one, which
    /// rides the next snapshot; the render thread resizes the surface from it.
    pub(super) pending_geometry: Option<PendingWindowGeometry>,
    /// Forced full damage for a repaint that is not a resize (un-occlusion:
    /// the stale back buffer must be fully repainted). A resize already
    /// forces full damage, so this stays `None` for resizes.
    pub(super) pending_full_damage: Option<FullDamageReason>,
    /// A background change (`WindowHandle::set_background`) for the next
    /// snapshot; it stages full damage with it.
    pub(super) pending_background: Option<Color>,
    /// Lanes requested since the last produced frame (`RedrawSignal`, winit
    /// `RedrawRequested`, theme, accessibility, devtools). They force the next
    /// step to render even when no registration fires.
    requested: FrameDemand,
    /// Redraw-requesting input consumed since the last produced frame.
    input_consumed: bool,
    /// The render thread asked for a re-produce after a transient skip.
    pub(super) retry_pending: bool,
    /// The window's activity, which `SchedulerBinding::fire` admits ambient
    /// registrations by.
    pub(super) activity: ActivityState,
    /// The active scene last reported to the session store.
    last_reported_active_scene_id: Option<SceneId>,
    /// The native period the link reported when the host last read the
    /// window's display (S-05); `None` before the first tick.
    reported_native_period: Option<Duration>,
    /// The IME-allowed state last handed to the host, so an unchanged one is
    /// not sent again. `None` until the first poll.
    ime_allowed_applied: Option<bool>,
    /// The IME area last handed to the host, so a caret that has not moved
    /// by a whole logical pixel is not sent again. Cleared when IME is
    /// switched, so a field focused again gets its area again.
    ime_area_sent: Option<ImeArea>,
    /// Monotonic per-window frame counter, stamped onto each snapshot.
    pub(super) frame_id: u64,
    /// The running step's work deadline on the loop's clock (FW1'); `None`
    /// between steps. The accessibility build after publish runs under it.
    work_deadline: Option<Instant>,
    /// What this step's rebuild and layout deferred, applied after publish
    /// (FW1'). Kept between steps to reuse its buffer.
    deferred: Vec<DeferredWork>,
    /// Work items deferred since the window opened (FW1').
    deferrals_total: u64,
    /// Steps in a row each lane target was re-armed, and the runs that
    /// reached the stall threshold (FW1' decision 19).
    deferral_runs: DeferralRuns,
    clock: Arc<dyn Clock>,
    /// This window's FrameTimings hub, shared with the render thread.
    #[cfg(feature = "metrics")]
    timings: Arc<crate::metrics::WindowTimings>,
    /// How late the loop wakes and takes its link's ticks, copied to
    /// `timings` after each sample.
    #[cfg(feature = "metrics")]
    link_lateness: kui_frame::LinkLatenessTracker,
    /// The late latch's figures the next published frame carries to its
    /// commit (`FrameSnapshot::latch_carry`): the last published frame's u
    /// and the GPU term of each frame joined since.
    #[cfg(feature = "metrics")]
    latch_carry: kui_frame::timings::LatchCarry,
    /// The late latch's join totals (lapped, abandoned) last copied to
    /// `timings`.
    #[cfg(feature = "metrics")]
    latch_join_losses: (u64, u64),
    /// Redraw-requesting input consumed since the last produced frame.
    #[cfg(feature = "metrics")]
    pub(super) pending_input: crate::metrics::InputSpan,
    /// Visible marker for synthetic devtools pointer input, appended to each
    /// published frame. Inert until the first pointer command.
    #[cfg(feature = "devtools")]
    pub(super) devtools_cursor: crate::devtools::DevtoolsCursor,
    /// The lanes the last `run` fired (`testing`).
    #[cfg(feature = "testing")]
    last_fired: FrameDemand,
    /// Called before a produced frame's rebuild drains the dirty registry
    /// (`testing`; kui-test's `DirtyObserver`).
    #[cfg(feature = "testing")]
    rebuild_observer: Option<RebuildObserver>,
}

/// What a step calls with the dirty registry before a produced frame's
/// rebuild drains it (`testing`).
#[cfg(feature = "testing")]
type RebuildObserver = Box<dyn FnMut(&crate::reactive::DirtyRegistry) + Send>;

impl FrameStep {
    /// A step for a new window. The first frame carries the initial geometry
    /// with `FullDamageReason::InitialFrame`.
    pub fn new(parts: FrameStepParts) -> Self {
        let initial_geometry = WindowGeometry::new(parts.size, 1.0);
        let mut container = parts.container;
        // FW1': layout and rebuild read the work budget on the loop's clock.
        container.set_work_clock(Arc::clone(&parts.clock));
        Self {
            session_id: parts.session_id,
            host_calls: parts.host_calls,
            publisher: parts.publisher,
            container,
            command_tx: parts.command_tx,
            size: parts.size,
            scale_factor: 1.0,
            pending_geometry: Some(PendingWindowGeometry::new(
                initial_geometry,
                FullDamageReason::InitialFrame,
            )),
            pending_full_damage: None,
            pending_background: None,
            requested: FrameDemand::EMPTY,
            input_consumed: false,
            retry_pending: false,
            activity: ActivityState::ACTIVE,
            last_reported_active_scene_id: None,
            reported_native_period: None,
            ime_allowed_applied: None,
            ime_area_sent: None,
            frame_id: 0,
            work_deadline: None,
            deferred: Vec::new(),
            deferrals_total: 0,
            deferral_runs: DeferralRuns::default(),
            clock: parts.clock,
            #[cfg(feature = "metrics")]
            timings: parts.timings,
            #[cfg(feature = "metrics")]
            link_lateness: kui_frame::LinkLatenessTracker::default(),
            #[cfg(feature = "metrics")]
            latch_carry: kui_frame::timings::LatchCarry::default(),
            #[cfg(feature = "metrics")]
            latch_join_losses: (0, 0),
            #[cfg(feature = "metrics")]
            pending_input: crate::metrics::InputSpan::default(),
            #[cfg(feature = "devtools")]
            devtools_cursor: crate::devtools::DevtoolsCursor::default(),
            #[cfg(feature = "testing")]
            last_fired: FrameDemand::EMPTY,
            #[cfg(feature = "testing")]
            rebuild_observer: None,
        }
    }

    /// Produce one frame for `produce` at `now`, the loop's clock sample.
    ///
    /// The scheduler stepped with the same sample, so `produce.info.now` is
    /// `now` (or V(k), for a frame labelled into a slot that begins just
    /// after it). Registrations due by then fire in this frame, also when
    /// their deadline lies after V(k), and the rebuild, layout and record
    /// run on that same instant, so a consumer that compares a stored
    /// deadline (the long-press pump) sees what fired as due. The raw
    /// sample only stamps the frame's metrics and measures its cost `u`.
    #[allow(clippy::too_many_lines)]
    pub fn run(&mut self, produce: &Produce, now: Instant) -> StepOutcome {
        profiling::scope!("kui::frame_step");
        // The step's start on its record, after the iteration's event batch
        // was dispatched: `now` is the loop-top read before the batch, and
        // no clock is read between the batch and here, so this is the one
        // read a report needs to tell event dispatch from the step's work.
        // It exists only where frames are recorded (`metrics`).
        #[cfg(feature = "metrics")]
        let step_start = Instant::now();
        let info = &produce.info;
        // One writer: `FrameScheduler::produce` sets `info.now` from the
        // sample it stepped with, which is this `now`.
        debug_assert_eq!(info.now, now.max(info.begin));
        // Allocation accounting baseline (`metrics` only).
        #[cfg(feature = "metrics")]
        let alloc_snapshot_start = crate::alloc_counter::snapshot();
        // FW1': the step's work budget runs from its start on the loop's
        // clock: u(T), or u_tr(T) for a window's first frame (R1, R2).
        let work_deadline = now + step_budget(produce);
        self.work_deadline = Some(work_deadline);
        self.container.begin_frame_work(work_deadline);
        self.container.set_animation_time(info.now);
        let scheduler = self.container.scheduler().clone();
        // ADR-047 rule 2: fire this slot's registrations. What fired is
        // demand, and the binding has already marked every fired target.
        let fired = scheduler.fire(info, &self.activity);
        let lanes = fired.lanes;
        scheduler.recycle(fired);
        #[cfg(feature = "testing")]
        {
            self.last_fired = lanes;
        }
        if self.is_clean(lanes) {
            // FW1': accessibility subtrees a budget left continue in a
            // clean step: no record, no publish, nothing for the render
            // thread.
            if self.container.accessibility_continuation_pending() {
                self.emit_accessibility(false);
            }
            self.end_step();
            #[cfg(feature = "metrics")]
            {
                self.timings.note_clean_skip(now);
                self.timings
                    .note_slot_outcome(kui_frame::SlotOutcome::Clean);
                self.pending_input.clear();
            }
            return StepOutcome::Clean;
        }

        // The container resizes here (a UI concern that must precede
        // recording); the GPU-surface resize rides the snapshot.
        let pending_geometry = self.apply_pending_geometry();
        #[cfg(feature = "testing")]
        if let Some(observe) = self.rebuild_observer.as_mut() {
            observe(&self.container.dirty_registry());
        }
        #[cfg_attr(not(feature = "metrics"), allow(unused_variables))]
        let (tree_or_overlay_changed, after_rebuild, after_layout) = self.rebuild_and_layout();
        // FW1': what rebuild and layout deferred, applied after publish.
        self.container.take_deferred_work_into(&mut self.deferred);
        let mut snapshot = {
            profiling::scope!("kui::collect_primitives");
            // Recycle a spent snapshot shell when one is pooled (audits C7
            // and C-017): no full-stream allocation or copy per frame.
            let shell = match &self.publisher {
                FramePublisher::Render(thread) => thread.take_shell(),
                #[cfg(feature = "testing")]
                FramePublisher::Capture(sink) => sink.take_shell(),
            };
            self.container.render_owned_snapshot_reusing(shell)
        };
        #[cfg_attr(not(feature = "metrics"), allow(unused_variables))]
        let after_render = Instant::now();
        self.frame_id = self.frame_id.wrapping_add(1);
        snapshot.frame_id = self.frame_id;
        snapshot.viewport = self.size;
        snapshot.scale_factor = self.scale_factor;
        // The render-stage budget r(T) of the display's native period bounds
        // optional render-thread work (boundary population, V1-D18). A link
        // the OS runs below the display's rate keeps the native budget, so
        // an underclocked link does not loosen population (S-12). The
        // stages reserve the m the frame was scheduled with (L5).
        let reserve = info.target.saturating_duration_since(info.deadline);
        snapshot.render_budget =
            kui_frame::StageBudgets::for_period(info.native_period, reserve).render;
        // What the frame's presented time is measured against.
        snapshot.target = Some(info.target);
        snapshot.deadline = Some(info.deadline);
        snapshot.native_period = info.native_period;
        // Render-thread surface and damage mutations ride the frame they
        // apply to, ordered against it with no separate channel.
        snapshot.pending_geometry = pending_geometry;
        snapshot.background = self.pending_background.take();
        snapshot.force_full_damage = full_damage_to_ride(
            pending_geometry.is_some() && snapshot.background.is_none(),
            self.pending_full_damage.take(),
        );
        // What the frame was for and what its step did, from bits the step
        // already holds, before the demand is cleared.
        #[cfg(feature = "metrics")]
        let class = {
            use kui_frame::timings::FrameClass;
            FrameClass::from_demand(lanes.union(self.requested))
                .with_if(FrameClass::REBUILT, tree_or_overlay_changed)
                .with_if(FrameClass::RECONCILED, self.container.reconciled())
                .with_if(FrameClass::LAID_OUT, self.container.laid_out())
                .with_if(FrameClass::INPUT, self.input_consumed)
                .with_if(FrameClass::GEOMETRY, pending_geometry.is_some())
        };
        self.requested = FrameDemand::EMPTY;
        self.input_consumed = false;
        self.retry_pending = false;
        #[cfg(feature = "metrics")]
        self.stamp_ui_frame(
            &mut snapshot,
            info,
            UiStageInstants {
                produce_start: now,
                step_start,
                rebuilt: after_rebuild,
                laid_out: after_layout,
                recorded: after_render,
            },
            !lanes.is_empty(),
            u32::try_from(self.deferred.len()).unwrap_or(u32::MAX),
        );
        // Append the visible devtools cursor marker over the recorded frame.
        // Kept 1:1 with `primitive_ids`; it forces a full redraw so the damage
        // differ needs no stable diff ids for the overlay primitives.
        #[cfg(feature = "devtools")]
        {
            let overlay = self.devtools_cursor.primitives(snapshot.frame_id);
            if !overlay.is_empty() {
                for (prim, id) in overlay {
                    snapshot.primitives.push(prim);
                    snapshot.primitive_ids.push(id);
                }
                snapshot.force_full_damage =
                    snapshot.force_full_damage.or(Some(FullDamageReason::Input));
            }
        }
        // Full damage is final once the devtools overlay has had its say.
        #[cfg(feature = "metrics")]
        {
            use kui_frame::timings::FrameClass;
            snapshot.timings.class = class.with_if(
                FrameClass::FULL_DAMAGE,
                snapshot.force_full_damage.is_some(),
            );
            snapshot.timings.kind = Some(info.kind);
            snapshot.timings.set_latch(produce.latch);
            snapshot.latch_carry = std::mem::take(&mut self.latch_carry);
        }

        {
            profiling::scope!("kui::publish_frame");
            // Non-blocking hand-off to the render thread's latest-wins
            // mailbox: the UI thread never waits on the GPU or vsync.
            match &mut self.publisher {
                FramePublisher::Render(thread) => thread.publish(snapshot),
                #[cfg(feature = "testing")]
                FramePublisher::Capture(sink) => sink.publish(snapshot),
            }
        }
        let after_publish = self.clock.now();
        #[cfg(feature = "metrics")]
        let phase_stamps = FramePhaseStamps {
            start: now,
            after_rebuild,
            after_layout,
            after_render,
            after_publish: Instant::now(),
        };
        // FW1': accessibility is built after publish, off the
        // input-to-present path (design §1 step 12); then what this frame
        // deferred re-arms demand (ADR-047 rule 2).
        self.emit_accessibility(tree_or_overlay_changed);
        self.apply_deferred();
        self.end_step();
        // The allocation delta still covers the accessibility build, as it
        // did before it moved, so the allocation rows stay comparable.
        #[cfg(feature = "metrics")]
        record_frame_phase_metrics(phase_stamps, alloc_snapshot_start);
        // Frame marker for the optional Puffin CPU profiler.
        profiling::finish_frame!();
        let ui = after_publish.saturating_duration_since(now);
        // The record keeps the u the estimator takes from this outcome:
        // the next frame carries it to the commit, which holds the lock.
        #[cfg(feature = "metrics")]
        self.latch_carry.set_ui(
            self.frame_id,
            u64::try_from(ui.as_nanos()).unwrap_or(u64::MAX),
        );
        StepOutcome::Published {
            frame_id: self.frame_id,
            ui,
        }
    }

    /// Whether this step can skip record and publish: nothing fired, nothing
    /// was requested or consumed, no marks are pending, and no render-thread
    /// state is staged. demand-api's `frame_demand(fired, riders)`, inlined:
    /// each term is one of its riders.
    pub(super) fn is_clean(&self, fired: FrameDemand) -> bool {
        fired.is_empty()
            && self.requested.is_empty()
            && !self.input_consumed
            && !self.retry_pending
            && !self.has_pending_marks()
            && self.pending_geometry.is_none()
            && self.pending_full_damage.is_none()
    }

    /// Marks already pending in the window's dirty registry (demand-api's
    /// `pending_marks` rider): an input handler, an async write or a fired
    /// target marked, and its wake coalesced.
    pub(crate) fn has_pending_marks(&self) -> bool {
        self.container.has_pending_dirty() || self.container.dirty_registry().has_layout_changed()
    }

    /// Work a later step owes (FW1'): marks pending in the dirty registry,
    /// or accessibility subtrees left to build. A `STATE` wake is demand
    /// while this holds.
    pub(crate) fn has_deferred_work(&self) -> bool {
        self.has_pending_marks() || self.container.accessibility_continuation_pending()
    }

    /// Redraw-requesting input stamped `timestamp` (its event time: the OS
    /// event time, or the receive time when the host had none; and the
    /// main thread's receipt, which the scheduler reads), dequeued at
    /// `now`. The next frame must render, and with `metrics` it rides that
    /// frame's input-latency record, measured from the event time, with its
    /// receipt and what the host knew of its OS time beside it. Input taken
    /// while the window is occluded is not recorded: nothing presents it.
    /// The window task notes the link-slot demand.
    pub(crate) fn note_input(&mut self, timestamp: EventTimestamp, now: Instant, occluded: bool) {
        self.input_consumed = true;
        #[cfg(feature = "metrics")]
        if !occluded {
            self.pending_input.note_timestamp(timestamp, now);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = (timestamp, now, occluded);
    }

    /// Update the scale factor for the window.
    pub(crate) fn set_scale_factor(&mut self, scale_factor: f64) {
        let geometry = WindowGeometry::new(self.size, scale_factor);
        self.scale_factor = geometry.scale_factor;
        self.container
            .update_viewport_geometry(self.size, self.scale_factor as f32);
        if let Some(pending) = &mut self.pending_geometry {
            pending.geometry = pending.geometry.with_scale_factor(self.scale_factor);
        }
    }

    /// Shut the mailbox down and join the render thread; a headless capture
    /// has nothing to join.
    pub(crate) fn shutdown(&mut self) {
        match &mut self.publisher {
            FramePublisher::Render(thread) => thread.shutdown_and_join(),
            #[cfg(feature = "testing")]
            FramePublisher::Capture(_) => {}
        }
    }

    pub(crate) fn sync_active_scene_state(&mut self) {
        let active_scene_id = self.container.active_scene_id().cloned();
        if active_scene_id == self.last_reported_active_scene_id {
            return;
        }
        self.last_reported_active_scene_id = active_scene_id.clone();
        let _ = self.command_tx.send(AppCommand::UpdateSessionState {
            session_id: self.session_id,
            active_scene_id,
        });
    }

    /// Ask the host to re-read the window's display when the link's
    /// native period moved (S-05): a mode change on the same display
    /// (ProMotion set to a fixed 60 Hz, a new rate in System Settings)
    /// reaches the link, but winit sends no event for it. One compare per
    /// tick, no allocation, and one command per change. The host's command
    /// queue is bounded and shared by every window: a report it refuses
    /// because it is full is sent again on the next tick. A host that has
    /// exited reads nothing, so its refusal counts as delivered.
    pub(crate) fn note_native_period(&mut self, native_period: Duration) {
        let (session_id, command_tx) = (self.session_id, &self.command_tx);
        report_native_period(
            &mut self.reported_native_period,
            native_period,
            |native_period| {
                command_tx.send(AppCommand::NativePeriodChanged {
                    session_id,
                    native_period,
                }) != Err(HostSendError::Full)
            },
        );
    }

    /// After an input: hand the host the cursor, visibility, pointer-grab
    /// and IME-allowed changes since the last call. The IME area waits for
    /// layout; see [`Self::apply_host_calls_after_layout`].
    pub(crate) fn apply_host_calls(&mut self) {
        self.write_host_calls(false);
    }

    /// After layout: [`Self::apply_host_calls`], and the focused text
    /// input's caret when it moved by a whole logical pixel while IME is
    /// allowed, so the OS input method opens its candidate window at the
    /// caret. The caret is a layout product, so input alone does not send
    /// it.
    pub(crate) fn apply_host_calls_after_layout(&mut self) {
        self.write_host_calls(true);
    }

    /// Each call is state, so only the newest value matters: the changes go
    /// into the window's host-call cell in one write, which wakes the host
    /// once until it takes them. The focused element is found once for the
    /// IME switch and the caret. Nothing here waits on the main thread, and
    /// nothing is written when nothing changed.
    fn write_host_calls(&mut self, after_layout: bool) {
        // After an input the caret is not read: its rectangle is right only
        // after layout.
        let focused = if after_layout {
            self.container.focused_text_input()
        } else {
            FocusedTextInput {
                accepts_text_input: self.container.focused_element_accepts_text_input(),
                ime_cursor_area: None,
            }
        };
        let mut calls = HostCalls::default();
        let interaction_state = self.container.interaction_state_mut();
        if interaction_state.cursor_changed() {
            calls.cursor = Some(interaction_state.current_cursor().to_winit());
            interaction_state.acknowledge_cursor_change();
        }
        if interaction_state.cursor_visibility_changed() {
            calls.cursor_visible = Some(interaction_state.is_cursor_visible());
            interaction_state.acknowledge_cursor_visibility_change();
        }
        if interaction_state.pointer_grab_changed() {
            let grab = interaction_state.is_pointer_grab_active();
            interaction_state.acknowledge_pointer_grab_change();
            // `Confined` on Windows and X11; skipped on macOS (AppKit tracks
            // drags past the edge, and its only mode, `Locked`, freezes the
            // cursor mid-drag) and Wayland (only the wrong-semantics
            // `Locked` exists). The host logs a grab that fails; dispatch
            // never waits on it.
            if Self::platform_supports_confined_grab() {
                calls.grab = Some(if grab {
                    CursorGrabMode::Confined
                } else {
                    CursorGrabMode::None
                });
            }
        }
        // Mirror the focused element's text-input interest into the OS IME
        // state (audit C-004): enabled exactly while a text input is
        // focused. Without it the platform never delivers `Ime::*` events,
        // and leaving it on globally swallows plain keystrokes into
        // composition on some layouts.
        let ime_allowed = focused.accepts_text_input;
        if self.ime_allowed_applied != Some(ime_allowed) {
            calls.ime_allowed = Some(ime_allowed);
            self.ime_allowed_applied = Some(ime_allowed);
            self.ime_area_sent = None;
        }
        if after_layout && ime_allowed {
            calls.ime_area = ime_area_to_send(&mut self.ime_area_sent, focused.ime_cursor_area);
        }
        if !calls.is_empty() {
            profiling::scope!("kui::host_calls");
            self.host_calls.write(calls);
        }
    }

    /// Whether the platform supports `CursorGrabMode::Confined` with drag
    /// semantics. macOS and Wayland are excluded.
    #[inline]
    const fn platform_supports_confined_grab() -> bool {
        !cfg!(target_os = "macos")
    }

    /// Take the coalesced pending geometry and apply its UI half; the GPU
    /// surface resize rides the snapshot to the render thread.
    fn apply_pending_geometry(&mut self) -> Option<PendingWindowGeometry> {
        let pending = self.pending_geometry.take()?;
        let geometry = pending.geometry;
        self.size = geometry.logical_size;
        self.scale_factor = geometry.scale_factor;
        // PPD-7: this step rebuilds and lays out next, so a size-class or
        // scale change is reconciled in it and asks for no further frame.
        self.container
            .update_viewport_geometry_in_frame(self.size, self.scale_factor as f32);
        Some(pending)
    }

    /// Rebuild → layout → host calls, IME area and scene sync. Returns
    /// whether the tree or an overlay changed (the accessibility gate's
    /// input) and the instants after rebuild and after layout.
    /// Accessibility is built after publish ([`Self::emit_accessibility`],
    /// FW1').
    fn rebuild_and_layout(&mut self) -> (bool, Instant, Instant) {
        let tree_or_overlay_changed = {
            profiling::scope!("kui::rebuild");
            self.container.rebuild()
        };
        let after_rebuild = Instant::now();
        {
            profiling::scope!("kui::layout");
            self.container.layout();
        }
        // `rebuild()` refreshes cursor-only state and `layout()` refreshes
        // after path or layout changes: hand the host the pending OS calls
        // here, without resolving the cursor a second time, with the caret
        // that layout placed.
        self.apply_host_calls_after_layout();
        self.sync_active_scene_state();
        let after_layout = Instant::now();
        (tree_or_overlay_changed, after_rebuild, after_layout)
    }

    /// Build and send this frame's accessibility update, after publish and
    /// under the step's work budget (FW1'). The change gate is unchanged: a
    /// paint-only frame builds and sends nothing. Subtrees the budget left
    /// are deferred, and the next step continues them.
    fn emit_accessibility(&mut self, tree_or_overlay_changed: bool) {
        let emit = {
            profiling::scope!("kui::accessibility_update");
            let budget = match self.work_deadline {
                Some(deadline) => WorkBudget::until(deadline, &*self.clock),
                None => WorkBudget::unbounded(),
            };
            self.container
                .accessibility_update(tree_or_overlay_changed, budget)
        };
        if let Some(update) = emit.update {
            profiling::scope!("kui::accessibility_send");
            let _ = self.command_tx.send(AppCommand::AccessibilityUpdate {
                session_id: self.session_id,
                update,
            });
        }
        if emit.deferred {
            self.defer(DeferredWork::Accessibility);
        }
    }

    /// Re-arm what this step deferred (FW1'), and note each lane target's
    /// run of re-arms (decision 19). Every step that reaches here notes its
    /// batch, empty or not. A clean step notes nothing: it runs only with
    /// no mark pending, so it follows a step that re-armed no lane item,
    /// unless a layout outside a step (an event's) serviced a re-arm's mark
    /// first; that run then goes on to the next step that notes.
    fn apply_deferred(&mut self) {
        let mut deferred = std::mem::take(&mut self.deferred);
        self.deferral_runs.note_step(&deferred);
        for &work in &deferred {
            self.defer(work);
        }
        // Cleared, not consumed: the buffer is the next step's.
        deferred.clear();
        self.deferred = deferred;
    }

    /// Close the step's work window (FW1').
    const fn end_step(&mut self) {
        self.work_deadline = None;
        self.container.end_frame_work();
    }

    /// Stamp the UI stages, the frame's slot and link boundaries and its
    /// consumed input onto the outgoing snapshot, and account the produce to
    /// the scheduler slot. Write-only: nothing here feeds back into pacing.
    #[cfg(feature = "metrics")]
    fn stamp_ui_frame(
        &mut self,
        snapshot: &mut crate::render::FrameSnapshot,
        info: &kui_frame::FrameInfo,
        ui: UiStageInstants,
        lane_continues: bool,
        deferred_items: u32,
    ) {
        self.timings
            .note_produced_in_slot(info, ui.produce_start, lane_continues);
        snapshot.timings = ui_frame_timings(
            snapshot.frame_id,
            info,
            ui,
            std::mem::take(&mut self.pending_input),
            deferred_items,
        );
    }
}

impl FrameStep {
    /// The loop took `tick`, the link's `delivered`-th, at its clock
    /// sample `now` ([`kui_frame::LinkLatenessTracker::on_tick`]); the
    /// window's timings copy the bucket it changed.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_link_tick(
        &mut self,
        tick: &kui_frame::LinkTick,
        delivered: u64,
        taken: kui_frame::TickTaken,
        now: Instant,
    ) {
        let change = self.link_lateness.on_tick(tick, delivered, taken, now);
        self.timings
            .note_link_lateness(self.link_lateness.summary(), change);
    }

    /// The parked loop woke for its deadline `at` at its clock sample
    /// `now`.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_timed_wake(&mut self, at: Instant, now: Instant) {
        let change = self.link_lateness.on_deadline(at, now);
        self.timings
            .note_link_lateness(self.link_lateness.summary(), change);
    }

    /// A parked loop's wake started a frame planned for `due` (`start`
    /// says what started it), at the clock sample `now`.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_frame_start(
        &mut self,
        start: kui_frame::FrameStart,
        due: Instant,
        now: Instant,
    ) {
        let change = self.link_lateness.on_frame_start(start, due, now);
        self.timings
            .note_link_lateness(self.link_lateness.summary(), Some(change));
    }

    /// The link lateness so far, frame starts included.
    #[cfg(feature = "metrics")]
    pub(crate) const fn link_lateness(&self) -> &kui_frame::LinkLateness {
        self.link_lateness.summary()
    }

    /// A deadline landed after the iteration's clock sample `now`, while
    /// the loop was working.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_deadline_landed_while_busy(&mut self) {
        self.link_lateness.on_landed_while_busy();
        self.timings
            .note_link_lateness(self.link_lateness.summary(), None);
    }

    /// The link (re)started: the gap to its next tick is not a skip.
    #[cfg(feature = "metrics")]
    pub(crate) const fn restart_link_lateness(&mut self) {
        self.link_lateness.restart();
    }

    /// Record the link's tick arrival kind beside the lateness summary.
    #[cfg(feature = "metrics")]
    pub(crate) fn set_link_tick_arrival(&mut self, arrival: kui_frame::TickArrival) {
        self.link_lateness.set_tick_arrival(arrival);
        self.timings.note_link_tick_arrival(arrival);
    }

    /// The late latch joined a frame's costs: the next published frame
    /// carries its GPU term to its record, beside the u carried already.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_latch_joined(&mut self, joined: kui_frame::JoinedCosts) {
        self.latch_carry.push_gpu(
            joined.frame_id,
            u64::try_from(joined.gpu.as_nanos()).unwrap_or(u64::MAX),
        );
    }

    /// The late latch's join totals, copied to the window's timings
    /// only when one changed: at a steady frame rate they never do, so the
    /// frame path stores nothing.
    #[cfg(feature = "metrics")]
    pub(crate) fn note_latch_join_losses(&mut self, lapped: u64, abandoned: u64) {
        if (lapped, abandoned) != self.latch_join_losses {
            self.latch_join_losses = (lapped, abandoned);
            self.timings.set_latch_join_losses(lapped, abandoned);
        }
    }

    /// This window's FrameTimings hub.
    #[cfg(all(feature = "metrics", feature = "testing"))]
    pub(crate) const fn timings(&self) -> &Arc<crate::metrics::WindowTimings> {
        &self.timings
    }

    /// Request `lane` for the next frame (it forces the frame to render).
    pub(crate) fn request(&mut self, lane: Lane) {
        self.requested.insert(lane);
    }

    /// Request every lane of `demand` for the next frame.
    pub(crate) fn request_lanes(&mut self, demand: FrameDemand) {
        self.requested = self.requested.union(demand);
    }

    /// The window's activity, which `SchedulerBinding::fire` pauses ambient
    /// registrations by.
    pub(crate) fn set_activity(&mut self, activity: ActivityState) {
        self.activity = activity;
    }

    /// Drop the input consumed so far (the window was covered).
    pub(crate) fn clear_consumed_input(&mut self) {
        #[cfg(feature = "metrics")]
        self.pending_input.clear();
    }

    /// Stage `geometry` to ride the next produced frame.
    pub(crate) fn stage_geometry(&mut self, geometry: WindowGeometry, reason: FullDamageReason) {
        self.scale_factor = geometry.scale_factor;
        self.pending_geometry = Some(PendingWindowGeometry::new(geometry, reason));
    }

    /// Stage a full repaint that is not a resize (un-occlusion).
    pub(crate) fn stage_full_damage(&mut self, reason: FullDamageReason) {
        self.pending_full_damage = Some(reason);
    }

    /// Stage the window's new background to ride the next produced frame,
    /// with the full repaint it needs.
    pub(crate) fn stage_background(&mut self, background: Color) {
        self.pending_background = Some(background);
        self.pending_full_damage = Some(FullDamageReason::Background);
    }

    /// Scene sync and host calls after an input event. The IME area waits
    /// for the frame's layout: a key moves the caret's index at once, but
    /// its rectangle is right only after layout.
    pub(crate) fn sync_after_input(&mut self) {
        self.sync_active_scene_state();
        self.apply_host_calls();
    }

    /// Defer `work` to a later frame and re-arm demand now (FW1', ADR-047
    /// rule 2). A lane item marks its target on the dirty registry, whose
    /// clean-to-dirty wake goes through `RedrawSignal`, as a fired target's
    /// mark does. An accessibility item wakes the window with `STATE`; the
    /// window task treats that wake as demand while the build is pending.
    pub(crate) fn defer(&mut self, work: DeferredWork) {
        self.deferrals_total = self.deferrals_total.saturating_add(1);
        match work {
            DeferredWork::Lane { target, lane } => {
                self.container.dirty_registry().mark_lane(target, lane);
            }
            DeferredWork::Accessibility => self.container.scheduler().wake(),
        }
    }
}

#[cfg(feature = "testing")]
impl FrameStep {
    /// A step for a window with no render thread, no winit window and no
    /// main thread: frames publish into a [`CaptureSink`], host calls wait
    /// in a cell nobody but [`Self::take_host_calls`] takes, and main-thread
    /// commands fail as `Closed`, which the
    /// step reads as a host that reads nothing. `period` seeds the window's
    /// FrameTimings (`metrics`). [`HeadlessLoop`](super::testing::HeadlessLoop)
    /// drives it under the window's scheduler.
    #[must_use]
    pub fn headless(
        container: ViewContainer,
        size: Size,
        period: Duration,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let id = crate::window::WindowId::next();
        let session_id = WindowSessionId::next();
        // The receiver rides the dropped tuple: every command send fails.
        let crate::event::ControlChannelsTx { command_tx, .. } =
            crate::event::create_control_channels(Arc::new(crate::event::wake_queue::NoHost)).0;
        #[cfg(feature = "metrics")]
        let timings = Arc::new(crate::metrics::WindowTimings::new(
            session_id,
            period,
            crate::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY,
        ));
        #[cfg(feature = "metrics")]
        let sink = CaptureSink::observing(Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let sink = {
            let _ = period;
            CaptureSink::default()
        };
        Self::new(FrameStepParts {
            session_id,
            host_calls: HostCallCell::counting(id).0,
            publisher: FramePublisher::Capture(sink),
            container,
            command_tx,
            size,
            clock,
            #[cfg(feature = "metrics")]
            timings,
        })
    }

    /// The capture sink of a step built by [`Self::headless`].
    #[must_use]
    pub const fn captured(&self) -> Option<&CaptureSink> {
        match &self.publisher {
            FramePublisher::Capture(sink) => Some(sink),
            FramePublisher::Render(_) => None,
        }
    }

    /// Take the host calls the step wrote since the last take, as the host
    /// does: re-arm the cell, then take.
    pub fn take_host_calls(&self) -> HostCalls {
        self.host_calls.take()
    }

    /// The lanes the last [`Self::run`] fired, also for a clean step.
    #[must_use]
    pub const fn last_fired(&self) -> FrameDemand {
        self.last_fired
    }

    /// Work items deferred since the window opened (FW1'): rebuild and
    /// layout items, and accessibility builds left over. Items a rebuild or
    /// layout outside a step deferred are re-armed by that pass, not by
    /// the step, and are not counted.
    #[must_use]
    pub const fn deferrals_total(&self) -> u64 {
        self.deferrals_total
    }

    /// Lane targets whose run of re-arms reached `STALLED_DEFERRAL_RUN`
    /// (120 steps in a row) since the window opened: each likely breaks
    /// `defer`'s progress contract (FW1' decision 19). 0 in a healthy
    /// window.
    #[must_use]
    pub const fn stalled_deferrals(&self) -> u64 {
        self.deferral_runs.stalled()
    }

    /// Call `observer` with the window's dirty registry before each
    /// produced frame's rebuild drains it.
    pub fn set_rebuild_observer(
        &mut self,
        observer: impl FnMut(&crate::reactive::DirtyRegistry) + Send + 'static,
    ) {
        self.rebuild_observer = Some(Box::new(observer));
    }
}

/// Pick the standalone full-damage cause to ride a snapshot. A resize
/// already forces full damage on the render thread, so a standalone cause is
/// suppressed when geometry rides the same frame.
#[inline]
pub(super) const fn full_damage_to_ride(
    has_pending_geometry: bool,
    staged: Option<FullDamageReason>,
) -> Option<FullDamageReason> {
    if has_pending_geometry { None } else { staged }
}

/// The IME area to send for `caret`, the focused text input's caret in
/// window logical coordinates: its whole-pixel area when that differs from
/// `sent`, the area last sent, which it then becomes. `None` when there is
/// no caret, or its area was sent already.
fn ime_area_to_send(sent: &mut Option<ImeArea>, caret: Option<Rect>) -> Option<ImeArea> {
    let area = ImeArea::from_rect(caret?);
    if *sent == Some(area) {
        return None;
    }
    *sent = Some(area);
    Some(area)
}

/// A step's work budget (FW1'): u(T) of the frame's native period as the
/// scheduler sized it (`Produce::budget`, ADR-047 rule R1), or the
/// transition maximum u_tr(T) for a window's first frame (rule R2).
///
/// u_tr uses the default m, [`LATCH_RESERVE`]: every kui host starts its
/// scheduler with it (the window task and HA1's `window_scheduler`), and a
/// window's first frame comes before its learned reserve (L5) moves it, so
/// R1 and R2 see the same m. A host that starts at another m passes it
/// here through `FrameStepParts`.
fn step_budget(produce: &Produce) -> Duration {
    if matches!(produce.info.kind, FrameKind::Initial) {
        StageBudgets::transition_maxima(produce.info.native_period, LATCH_RESERVE).ui
    } else {
        produce.budget
    }
}

/// A lane target re-armed in this many steps in a row is reported (FW1'
/// decision 19): one second of slots at 120 Hz (estimate). Legitimate
/// chunked work can run longer (50,000 task results at 100 a frame take
/// 500 frames, computed), so the report warns and never drops work.
const STALLED_DEFERRAL_RUN: u32 = 120;

/// Steps in a row in which each lane target was re-armed (FW1' decision
/// 19). A target that breaks `defer`'s progress contract is re-armed every
/// step for nothing; when its run reaches [`STALLED_DEFERRAL_RUN`] the step
/// warns once and counts it. Two buffers, swapped and reused: no allocation
/// once warm, and nothing to do while nothing defers. Each note is linear
/// in this step's items times the last step's, a handful in practice.
#[derive(Debug, Default)]
struct DeferralRuns {
    /// The last step's lane items and their run lengths.
    runs: Vec<(DeferredWork, u32)>,
    /// Scratch for the step being noted.
    next: Vec<(DeferredWork, u32)>,
    /// Runs that reached the threshold since the window opened.
    stalled: u64,
}

impl DeferralRuns {
    /// Note the items one step re-armed. Returns how many lane targets'
    /// runs reached [`STALLED_DEFERRAL_RUN`] in this step; each run is
    /// reported once. Accessibility items are not counted: every
    /// accessibility emit makes progress (decision 10).
    fn note_step(&mut self, step: &[DeferredWork]) -> u32 {
        if step.is_empty() && self.runs.is_empty() {
            return 0;
        }
        self.next.clear();
        let mut reached = 0;
        for &work in step {
            if !matches!(work, DeferredWork::Lane { .. })
                || self.next.iter().any(|&(held, _)| held == work)
            {
                continue;
            }
            let run = self
                .runs
                .iter()
                .find(|&&(held, _)| held == work)
                .map_or(1, |&(_, run)| run.saturating_add(1));
            if run == STALLED_DEFERRAL_RUN {
                reached += 1;
                tracing::warn!(
                    target: "kui::frame",
                    ?work,
                    run,
                    "a deferred item was re-armed in every step of a run; does its \
                     element make progress in each frame it runs? (the progress \
                     contract of LayoutCtx::defer and BuildContext::defer)"
                );
            }
            self.next.push((work, run));
        }
        std::mem::swap(&mut self.runs, &mut self.next);
        self.stalled = self.stalled.saturating_add(u64::from(reached));
        reached
    }

    /// Runs that reached the threshold since the window opened.
    #[cfg(any(test, feature = "testing"))]
    const fn stalled(&self) -> u64 {
        self.stalled
    }
}

/// Report the link's native period through `send` when it moved away from
/// the one in `reported`, which the host must hear about (S-05). `send`
/// returns whether the host took the report. Only a report it took is
/// recorded: one it refused is sent again on the next tick, which carries
/// the same period. The first period is only recorded: the host read the
/// display at `create_window`. It compares link readings with link
/// readings, since NSScreen's interval, the view link's `duration` and
/// CoreVideo's nominal period can differ by nanoseconds on one mode.
///
/// A reading within T/1024 ([`NATIVE_PERIOD_PRECISION_DIVISOR`]) of the
/// recorded one is the same mode, and leaves the record as it is: the
/// scheduler holds the same readings the same way. The view link's
/// `RateFollower` keeps its reading bit-identical within that bound, but
/// a follower that holds no reading (a display above 400 Hz, whose every
/// `duration` is out of range) leaves the tick its cadence, a difference
/// of two stamps on the 41.67 ns host-time grid, which can move by a grid
/// step from one tick to the next. An exact compare would then send the
/// host a re-read of the display on most ticks. A 60 to 59.94 Hz move
/// (16,667 ns, past T/1024 = 16,276 ns) is still a change.
fn report_native_period(
    reported: &mut Option<Duration>,
    native_period: Duration,
    send: impl FnOnce(Duration) -> bool,
) {
    let Some(held) = *reported else {
        *reported = Some(native_period);
        return;
    };
    let held = held.as_nanos();
    if native_period.as_nanos().abs_diff(held) <= held / NATIVE_PERIOD_PRECISION_DIVISOR {
        return;
    }
    if send(native_period) {
        *reported = Some(native_period);
    }
}

/// Instants a frame step captures for the UI stages of one produced frame.
#[cfg(feature = "metrics")]
#[derive(Clone, Copy)]
struct UiStageInstants {
    produce_start: Instant,
    /// `FrameStep::run` entry, after the iteration's event batch.
    step_start: Instant,
    rebuilt: Instant,
    laid_out: Instant,
    recorded: Instant,
}

/// The UI half of a frame's FrameTimings record. `RenderThread::publish`
/// stamps `Published`; the render thread stamps the render stages.
#[cfg(feature = "metrics")]
fn ui_frame_timings(
    frame_id: u64,
    info: &kui_frame::FrameInfo,
    ui: UiStageInstants,
    input: crate::metrics::InputSpan,
    deferred_items: u32,
) -> kui_frame::timings::FrameTimings {
    use kui_frame::timings::{FrameStage, FrameTimings};

    let mut record = FrameTimings::new(frame_id);
    record.slot_index = info.slot.0;
    record.set_link(info.begin, info.target, info.native_period);
    record.set_stamp(FrameStage::ProduceStart, ui.produce_start);
    record.step_start_ns = kui_frame::timings::stamp_ns(ui.step_start);
    record.set_stamp(FrameStage::Rebuilt, ui.rebuilt);
    record.set_stamp(FrameStage::LaidOut, ui.laid_out);
    // FW1': accessibility is built after publish; the stage keeps its slot.
    record.set_stamp(FrameStage::A11yDone, ui.laid_out);
    record.set_stamp(FrameStage::Recorded, ui.recorded);
    record.deferred_items = deferred_items;
    input.apply_to(&mut record);
    record
}

/// Per-phase instants for the global metrics collector. They cover the UI
/// pipeline only, ending at the publish: present is async on the render
/// thread, which measures it.
#[cfg(feature = "metrics")]
#[derive(Clone, Copy)]
struct FramePhaseStamps {
    start: Instant,
    after_rebuild: Instant,
    after_layout: Instant,
    after_render: Instant,
    after_publish: Instant,
}

/// Record per-phase durations and the frame's allocation delta into the
/// global metrics collector. The render phase is primitive collection plus
/// the publish, one bucket, as tracing reports slow frames.
#[cfg(feature = "metrics")]
fn record_frame_phase_metrics(
    s: FramePhaseStamps,
    alloc_snapshot_start: crate::alloc_counter::AllocSnapshot,
) {
    let rebuild_dur = s.after_rebuild.duration_since(s.start);
    let layout_dur = s.after_layout.duration_since(s.after_rebuild);
    let render_dur = s.after_render.duration_since(s.after_layout);
    let render_phase_dur = render_dur + s.after_publish.duration_since(s.after_render);
    let total = s.after_publish.duration_since(s.start);
    crate::metrics::metrics().record_frame_phase_times(
        rebuild_dur,
        layout_dur,
        render_phase_dur,
        total,
    );
    let alloc_delta = crate::alloc_counter::snapshot().delta_since(alloc_snapshot_start);
    crate::metrics::metrics().record_frame_allocs(alloc_delta);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_suppresses_standalone_full_damage() {
        assert_eq!(
            full_damage_to_ride(true, Some(FullDamageReason::InitialFrame)),
            None
        );
    }

    #[test]
    fn unocclude_full_damage_rides_without_a_resize() {
        assert_eq!(
            full_damage_to_ride(false, Some(FullDamageReason::InitialFrame)),
            Some(FullDamageReason::InitialFrame)
        );
    }

    #[cfg(feature = "testing")]
    #[test]
    fn a_capture_sink_keeps_the_newest_frame_and_recycles_the_one_before() {
        use crate::render::FrameSnapshot;

        let mut sink = CaptureSink::default();
        assert!(sink.latest().is_none());
        assert!(sink.take_shell().is_none(), "the shell pool starts empty");
        for frame_id in 1..=3 {
            let mut snapshot =
                FrameSnapshot::from_recording(Vec::new(), Vec::new(), Vec::new(), None);
            snapshot.frame_id = frame_id;
            snapshot.force_full_damage = Some(FullDamageReason::InitialFrame);
            sink.publish(snapshot);
            let latest = sink.latest().expect("the frame just published");
            assert_eq!(latest.frame_id, frame_id);
            assert_eq!(
                latest.force_full_damage,
                Some(FullDamageReason::InitialFrame),
                "the newest frame keeps its riders for the test to read"
            );
        }
        assert_eq!(sink.published(), 3);
        let shell = sink.take_shell().expect("frames 1 and 2 were recycled");
        assert!(
            shell.force_full_damage.is_none(),
            "a recycled shell is rider-clean"
        );
        assert!(sink.take_shell().is_some());
        assert!(
            sink.take_shell().is_none(),
            "the newest frame is kept, not recycled"
        );
    }

    /// A headless step publishes each frame it produces into its own
    /// capture sink, riders included, reports the lanes every run fired,
    /// a clean one too, and calls its rebuild observer once per produced
    /// frame. The window's scheduler asks for the first frame on its first
    /// step.
    #[cfg(feature = "testing")]
    #[test]
    fn a_headless_step_captures_each_frame_it_produces() {
        use std::sync::atomic::{AtomicU32, Ordering};

        use kui_frame::{Decision, FrameKind, LATCH_RESERVE, ManualClock, SlotIndex, TickArrival};

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;

        const PERIOD: Duration = Duration::from_nanos(8_333_333);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let container = ViewContainer::new(
            Box::new(|| Box::new(crate::component::Empty) as Box<dyn crate::component::AnyView>),
            runtime.handle().clone(),
            WakeSlot::new(),
        );
        let start = Instant::now();
        let clock = Arc::new(ManualClock::new(start));
        let size = Size::new(200.0, 100.0);
        let mut step = FrameStep::headless(
            container,
            size,
            PERIOD,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        let rebuilds = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&rebuilds);
        step.set_rebuild_observer(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        });

        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame on its first step");
        };
        assert_eq!(
            (first.info.kind, first.info.period),
            (FrameKind::Initial, PERIOD),
            "the window's initial frame, on the window's period"
        );
        assert!(matches!(
            step.run(&first, start),
            StepOutcome::Published { frame_id: 1, .. }
        ));
        let frame = step
            .captured()
            .and_then(CaptureSink::latest)
            .expect("the first frame is captured");
        assert_eq!(frame.viewport, size);
        assert_eq!(
            frame.pending_geometry.map(|pending| pending.damage_reason),
            Some(FullDamageReason::InitialFrame),
            "the initial geometry rides the first frame"
        );
        assert!(step.last_fired().is_empty(), "nothing fired: {first:?}");
        assert_eq!(rebuilds.load(Ordering::Relaxed), 1);

        // The next slots, labelled as the scheduler labels content frames.
        let slot = |k: u32| {
            let begin = first.info.begin + PERIOD * k;
            clock.set(begin);
            let mut produce = first;
            produce.info.slot = SlotIndex(first.info.slot.0 + u64::from(k));
            produce.info.begin = begin;
            produce.info.now = begin;
            produce.info.target = begin + PERIOD;
            produce.info.deadline = begin + PERIOD - LATCH_RESERVE;
            produce.info.kind = FrameKind::Content;
            produce
        };
        step.container.scheduler().request_frame(Lane::Paint);
        let second = slot(1);
        assert!(matches!(
            step.run(&second, second.info.now),
            StepOutcome::Published { frame_id: 2, .. }
        ));
        assert!(
            step.last_fired().contains(Lane::Paint),
            "the lane request fired in the second frame"
        );
        assert_eq!(rebuilds.load(Ordering::Relaxed), 2);
        let third = slot(2);
        assert!(
            matches!(step.run(&third, third.info.now), StepOutcome::Clean),
            "nothing was pending"
        );
        assert!(
            step.last_fired().is_empty(),
            "a clean run reports that it fired nothing"
        );
        assert_eq!(
            rebuilds.load(Ordering::Relaxed),
            2,
            "a clean run has no rebuild to observe"
        );
        let sink = step.captured().expect("a headless step captures");
        assert_eq!(sink.published(), 2);
        assert_eq!(
            sink.latest().map(|frame| frame.frame_id),
            Some(2),
            "a clean run keeps the captured frame"
        );
        #[cfg(feature = "metrics")]
        {
            use kui_frame::SlotOutcome;

            assert_eq!(
                step.timings.ring().total_committed(),
                2,
                "each captured frame's record reaches the window's own timings hub"
            );
            let counts = step.timings.slot_outcomes(third.info.now);
            assert_eq!(
                counts.get(SlotOutcome::Produced),
                2,
                "a captured frame counts as a render thread's submitted one"
            );
            assert_eq!(
                counts.get(SlotOutcome::Clean),
                1,
                "the clean run counts once"
            );
        }
    }

    /// A frame's record names its class: the window's first frame mounts
    /// the tree, lays it out and applies the window's geometry; a frame
    /// whose only demand is a Paint request repaints only.
    #[cfg(all(feature = "testing", feature = "metrics"))]
    #[test]
    fn a_paint_only_frame_and_a_rebuilding_frame_carry_different_classes() {
        use kui_frame::timings::FrameClass;
        use kui_frame::{Decision, LATCH_RESERVE, ManualClock, SlotIndex, TickArrival};

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;

        const PERIOD: Duration = Duration::from_nanos(8_333_333);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let container = ViewContainer::new(
            Box::new(|| Box::new(crate::component::Empty) as Box<dyn crate::component::AnyView>),
            runtime.handle().clone(),
            WakeSlot::new(),
        );
        let start = Instant::now();
        let clock = Arc::new(ManualClock::new(start));
        let mut step = FrameStep::headless(
            container,
            Size::new(200.0, 100.0),
            PERIOD,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame");
        };
        step.run(&first, start);
        // The capture sink commits each frame's record to the window's
        // timings, as the render thread does.
        let class_of = |step: &FrameStep| {
            let mut records = Vec::new();
            step.timings.ring().latest(1, &mut records);
            records.last().expect("a committed record").class
        };
        let mounted = class_of(&step);

        let begin = first.info.begin + PERIOD;
        clock.set(begin);
        let mut second = first;
        second.info.slot = SlotIndex(first.info.slot.0 + 1);
        second.info.begin = begin;
        second.info.now = begin;
        second.info.target = begin + PERIOD;
        second.info.deadline = begin + PERIOD - LATCH_RESERVE;
        step.request(Lane::Paint);
        assert!(matches!(
            step.run(&second, begin),
            StepOutcome::Published { frame_id: 2, .. }
        ));
        let painted = class_of(&step);

        assert!(
            mounted.contains(
                FrameClass::REBUILT
                    .with(FrameClass::LAID_OUT)
                    .with(FrameClass::GEOMETRY)
            ),
            "the first frame rebuilt, laid out and resized: {mounted:?}"
        );
        assert!(!mounted.is_paint_only());
        assert_eq!(painted, FrameClass::PAINT, "a Paint request repaints only");
        assert!(painted.is_paint_only());
        assert_ne!(mounted, painted);
    }

    /// A record names the scheduler's frame kind and, beside what was
    /// asked, what happened: input consumed, a full redraw forced and the
    /// tree's reconcile run.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_record_carries_the_frame_kind_input_full_damage_and_reconcile_bits() {
        use kui_frame::timings::{FrameClass, FrameGroup, FrameTimings};
        use kui_frame::{Decision, FrameKind, LATCH_RESERVE, ManualClock, SlotIndex, TickArrival};

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;

        const PERIOD: Duration = Duration::from_nanos(8_333_333);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let container = ViewContainer::new(
            Box::new(|| Box::new(crate::component::Empty) as Box<dyn crate::component::AnyView>),
            runtime.handle().clone(),
            WakeSlot::new(),
        );
        let start = Instant::now();
        let clock = Arc::new(ManualClock::new(start));
        let mut step = FrameStep::headless(
            container,
            Size::new(200.0, 100.0),
            PERIOD,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame");
        };
        let newest = |step: &FrameStep| -> FrameTimings {
            let mut records = Vec::new();
            step.timings.ring().latest(1, &mut records);
            *records.last().expect("a committed record")
        };
        let next = |produce: &mut Produce, kind: FrameKind| {
            let begin = produce.info.begin + PERIOD;
            clock.set(begin);
            produce.info.slot = SlotIndex(produce.info.slot.0 + 1);
            produce.info.begin = begin;
            produce.info.now = begin;
            produce.info.target = begin + PERIOD;
            produce.info.deadline = begin + PERIOD - LATCH_RESERVE;
            produce.info.kind = kind;
            begin
        };
        step.run(&first, start);
        let mounted = newest(&step);
        assert_eq!(mounted.kind, Some(first.info.kind));
        assert!(
            mounted.class.contains(FrameClass::RECONCILED),
            "mounting runs the reconcile: {:?}",
            mounted.class
        );

        // Input with a forced full redraw, and nothing to reconcile.
        let mut produce = first;
        let begin = next(&mut produce, FrameKind::Input);
        step.note_input(EventTimestamp::new(begin, begin, 0), begin, false);
        step.stage_full_damage(FullDamageReason::Input);
        step.request(Lane::Paint);
        step.run(&produce, begin);
        let input = newest(&step);
        assert_eq!(input.kind, Some(FrameKind::Input));
        assert_eq!(
            input.class,
            FrameClass::PAINT
                .with(FrameClass::INPUT)
                .with(FrameClass::FULL_DAMAGE)
        );
        assert_eq!(input.class.group(), FrameGroup::FullDamage);
        assert!(
            !input.class.is_paint_only(),
            "a full redraw is not paint-only"
        );

        // An environment change reconciles the whole tree.
        let begin = next(&mut produce, FrameKind::Content);
        let _ = step.container.environment_mut();
        step.request(Lane::Rebuild);
        step.run(&produce, begin);
        let reconciled = newest(&step);
        assert_eq!(reconciled.kind, Some(FrameKind::Content));
        assert!(
            reconciled
                .class
                .contains(FrameClass::REBUILD.with(FrameClass::RECONCILED)),
            "{:?}",
            reconciled.class
        );
        assert!(!reconciled.class.contains(FrameClass::INPUT));
        assert_eq!(reconciled.class.group(), FrameGroup::Reconciled);
    }

    /// A record keeps the u the step hands the estimator: the step's clock
    /// sample to the loop clock's reading after the publish returned. The
    /// next frame carries it to its commit.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_record_keeps_the_latch_ui_cost_the_step_returns() {
        use kui_frame::{Decision, LATCH_RESERVE, ManualClock, SlotIndex, TickArrival};

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;

        const PERIOD: Duration = Duration::from_nanos(8_333_333);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let container = ViewContainer::new(
            Box::new(|| Box::new(crate::component::Empty) as Box<dyn crate::component::AnyView>),
            runtime.handle().clone(),
            WakeSlot::new(),
        );
        let start = Instant::now();
        let clock = Arc::new(ManualClock::new(start));
        let mut step = FrameStep::headless(
            container,
            Size::new(200.0, 100.0),
            PERIOD,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame");
        };
        // The loop clock reads 700 µs past the step's sample after the
        // publish.
        clock.set(start + Duration::from_micros(700));
        let StepOutcome::Published { frame_id, ui } = step.run(&first, start) else {
            panic!("the first frame publishes");
        };
        assert_eq!(ui, Duration::from_micros(700));
        let begin = first.info.begin + PERIOD;
        clock.set(begin);
        let mut second = first;
        second.info.slot = SlotIndex(first.info.slot.0 + 1);
        second.info.begin = begin;
        second.info.now = begin;
        second.info.target = begin + PERIOD;
        second.info.deadline = begin + PERIOD - LATCH_RESERVE;
        step.request(Lane::Paint);
        step.run(&second, begin);
        let mut records = Vec::new();
        step.timings.ring().latest(2, &mut records);
        let costs: Vec<(u64, Option<u64>)> = records
            .iter()
            .map(|record| (record.frame_id, record.latch_ui_ns))
            .collect();
        assert_eq!(
            costs,
            [(frame_id, Some(700_000)), (frame_id + 1, None)],
            "the second frame's commit set the first's u"
        );
    }

    /// The step builds accessibility after it records and publishes the
    /// frame, off the input-to-present path (FW1'; design §1 step 12). A
    /// leaf logs when the record renders it and when the accessibility
    /// build reads it; the window's first frame does both.
    #[cfg(feature = "testing")]
    #[test]
    fn accessibility_is_built_after_the_frame_is_recorded() {
        use kui_frame::{Decision, ManualClock, TickArrival};
        use parking_lot::Mutex;

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;
        use crate::accessibility::AccessibilityNode;
        use crate::component::{
            Accessible, AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, View,
        };
        use crate::interaction::ElementId;
        use crate::layout::BoxConstraints;
        use crate::render::RenderContext;

        type Log = Arc<Mutex<Vec<&'static str>>>;

        struct Logged {
            log: Log,
        }

        struct LoggedElement {
            id: ElementId,
            log: Log,
            dirty: DirtyFlags,
        }

        impl View for Logged {
            type Element = LoggedElement;

            fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
                LoggedElement {
                    id: ElementId::new(),
                    log: Arc::clone(&self.log),
                    dirty: DirtyFlags::default(),
                }
            }

            fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
                false
            }
        }

        impl Element for LoggedElement {
            fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
                constraints.constrain(Size::new(40.0, 40.0))
            }

            fn render(&self, _ctx: &mut RenderContext, _size: Size) {
                self.log.lock().push("record");
            }

            fn element_id(&self) -> ElementId {
                self.id
            }

            fn dirty_flags(&self) -> DirtyFlags {
                self.dirty
            }

            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.dirty)
            }

            fn as_accessible(&self) -> Option<&dyn Accessible> {
                Some(self)
            }
        }

        impl Accessible for LoggedElement {
            fn accessibility(&self) -> Option<AccessibilityNode> {
                self.log.lock().push("accessibility");
                None
            }
        }

        const PERIOD: Duration = Duration::from_nanos(8_333_333);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let log: Log = Arc::default();
        let view_log = Arc::clone(&log);
        let container = ViewContainer::new(
            Box::new(move || {
                Box::new(Logged {
                    log: Arc::clone(&view_log),
                }) as Box<dyn AnyView>
            }),
            runtime.handle().clone(),
            WakeSlot::new(),
        );
        let start = Instant::now();
        let mut step = FrameStep::headless(
            container,
            Size::new(200.0, 100.0),
            PERIOD,
            Arc::new(ManualClock::new(start)) as Arc<dyn Clock>,
        );
        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame on its first step");
        };
        assert!(matches!(
            step.run(&first, start),
            StepOutcome::Published { frame_id: 1, .. }
        ));
        assert_eq!(
            *log.lock(),
            ["record", "accessibility"],
            "the first frame is recorded, then its accessibility tree is built"
        );
    }

    /// The step's work budget is bounded only while the step runs (FW1'):
    /// a layout inside a step reads the step's deadline, and a layout
    /// outside one, after a clean step and after a published step, reads
    /// an unbounded budget.
    #[cfg(feature = "testing")]
    #[test]
    #[allow(clippy::too_many_lines)]
    fn the_work_budget_is_bounded_only_inside_a_step() {
        use kui_frame::{Decision, FrameKind, ManualClock, SlotIndex, TickArrival};
        use parking_lot::Mutex;

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;
        use crate::component::{AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, View};
        use crate::interaction::ElementId;
        use crate::layout::BoxConstraints;
        use crate::render::RenderContext;

        /// Whether each layout of the leaf read an unbounded budget.
        type Reads = Arc<Mutex<Vec<bool>>>;

        struct BudgetProbe {
            id: ElementId,
            reads: Reads,
        }

        struct BudgetProbeElement {
            id: ElementId,
            reads: Reads,
            dirty: DirtyFlags,
        }

        impl View for BudgetProbe {
            type Element = BudgetProbeElement;

            fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
                BudgetProbeElement {
                    id: self.id,
                    reads: Arc::clone(&self.reads),
                    dirty: DirtyFlags::default(),
                }
            }

            fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
                false
            }
        }

        impl Element for BudgetProbeElement {
            fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
                self.reads.lock().push(ctx.budget().is_unbounded());
                constraints.constrain(Size::new(40.0, 40.0))
            }

            fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

            fn element_id(&self) -> ElementId {
                self.id
            }

            fn dirty_flags(&self) -> DirtyFlags {
                self.dirty
            }

            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.dirty)
            }
        }

        const PERIOD: Duration = Duration::from_nanos(8_333_333);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let id = ElementId::new();
        let reads: Reads = Arc::default();
        let view_reads = Arc::clone(&reads);
        let container = ViewContainer::new(
            Box::new(move || {
                Box::new(BudgetProbe {
                    id,
                    reads: Arc::clone(&view_reads),
                }) as Box<dyn AnyView>
            }),
            runtime.handle().clone(),
            WakeSlot::new(),
        );
        let start = Instant::now();
        let mut step = FrameStep::headless(
            container,
            Size::new(200.0, 100.0),
            PERIOD,
            Arc::new(ManualClock::new(start)) as Arc<dyn Clock>,
        );
        // Re-lays the leaf outside any step and returns what each layout
        // of it read.
        let layout_outside_a_step = |step: &mut FrameStep| {
            let before = reads.lock().len();
            step.container.dirty_registry().mark_lane(id, Lane::Layout);
            step.container.rebuild();
            step.container.layout();
            reads.lock()[before..].to_vec()
        };

        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame on its first step");
        };
        assert!(matches!(
            step.run(&first, start),
            StepOutcome::Published { .. }
        ));
        assert_eq!(
            *reads.lock(),
            [false],
            "the first frame's layout is budgeted"
        );
        // Runs the `k`th slot after the first, labelled as the scheduler
        // labels content frames.
        let run_slot = |step: &mut FrameStep, k: u32| {
            let begin = first.info.begin + PERIOD * k;
            let mut produce = first;
            produce.info.slot = SlotIndex(first.info.slot.0 + u64::from(k));
            produce.info.begin = begin;
            produce.info.now = begin;
            produce.info.target = begin + PERIOD;
            produce.info.deadline = begin + PERIOD - LATCH_RESERVE;
            produce.info.kind = FrameKind::Content;
            step.run(&produce, begin)
        };

        // A lane request makes the next slot publish; the slot after it,
        // with nothing pending, is clean.
        step.container.scheduler().request_frame(Lane::Paint);
        assert!(matches!(
            run_slot(&mut step, 1),
            StepOutcome::Published { .. }
        ));
        assert!(
            matches!(run_slot(&mut step, 2), StepOutcome::Clean),
            "nothing was pending"
        );
        assert_eq!(
            layout_outside_a_step(&mut step),
            [true],
            "a clean step closes its work window"
        );

        step.container.scheduler().request_frame(Lane::Paint);
        assert!(matches!(
            run_slot(&mut step, 3),
            StepOutcome::Published { .. }
        ));
        assert_eq!(
            layout_outside_a_step(&mut step),
            [true],
            "a published step closes its work window"
        );
    }

    /// Accessibility subtrees a spent budget left are built by the next
    /// step even when it is clean (FW1'; design §1 step 12): a resize whose
    /// layout spends the step's budget publishes and defers the subtrees
    /// it could not build, and the clean step after it builds them without
    /// deferring again.
    #[cfg(feature = "testing")]
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_clean_step_continues_the_accessibility_build_a_spent_budget_left() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use kui_frame::{Decision, ManualClock, SlotIndex, TickArrival};

        use super::super::wake::WakeSlot;
        use super::super::window_task::window_scheduler;
        use crate::component::{
            AnyView, BuildContext, DirtyFlags, Element, Empty, LayoutCtx, View, VisualModifiers,
            ZStack,
        };
        use crate::composites::Button;
        use crate::interaction::ElementId;
        use crate::layout::BoxConstraints;
        use crate::render::RenderContext;

        /// How long the leaf's armed layout takes: past the step's budget,
        /// u(T) = 1.91 ms at 120 Hz, and inside one period.
        const STALL: Duration = Duration::from_millis(3);
        const PERIOD: Duration = Duration::from_nanos(8_333_333);

        /// A leaf whose layout takes `STALL` of the step's clock, once,
        /// when armed.
        struct Stall {
            armed: Arc<AtomicBool>,
            clock: Arc<ManualClock>,
        }

        struct StallElement {
            id: ElementId,
            armed: Arc<AtomicBool>,
            clock: Arc<ManualClock>,
            dirty: DirtyFlags,
        }

        impl View for Stall {
            type Element = StallElement;

            fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
                StallElement {
                    id: ElementId::new(),
                    armed: Arc::clone(&self.armed),
                    clock: Arc::clone(&self.clock),
                    dirty: DirtyFlags::default(),
                }
            }

            fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
                false
            }
        }

        impl Element for StallElement {
            fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
                if self.armed.swap(false, Ordering::SeqCst) {
                    self.clock.advance(STALL);
                }
                constraints.constrain(Size::new(40.0, 40.0))
            }

            fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

            fn element_id(&self) -> ElementId {
                self.id
            }

            fn dirty_flags(&self) -> DirtyFlags {
                self.dirty
            }

            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.dirty)
            }
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime");
        let start = Instant::now();
        let clock = Arc::new(ManualClock::new(start));
        let armed = Arc::new(AtomicBool::new(false));
        // The user view and two overlay entries: three root subtrees. Each
        // modal's content fills the window, so a resize leaves it at the
        // window's origin and no overlay eases to a new one.
        let view = {
            let (armed, clock) = (Arc::clone(&armed), Arc::clone(&clock));
            move || {
                Box::new(ZStack::new((
                    Stall {
                        armed: Arc::clone(&armed),
                        clock: Arc::clone(&clock),
                    },
                    Empty.with_modal(true, || Button::text("Lower").fill_width().fill_height()),
                    Empty.with_modal(true, || Button::text("Upper").fill_width().fill_height()),
                ))) as Box<dyn AnyView>
            }
        };
        let container =
            ViewContainer::new(Box::new(view), runtime.handle().clone(), WakeSlot::new());
        let mut step = FrameStep::headless(
            container,
            Size::new(400.0, 300.0),
            PERIOD,
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
        let Decision::Produce(first) = scheduler.step(start) else {
            panic!("the window's scheduler asks for the first frame on its first step");
        };
        assert!(matches!(
            step.run(&first, start),
            StepOutcome::Published { .. }
        ));
        // Runs the `k`th slot after the first, at its begin on the step's
        // clock, labelled as the scheduler labels content frames.
        let run_slot = |step: &mut FrameStep, k: u32| {
            let begin = first.info.begin + PERIOD * k;
            clock.set(begin);
            let mut produce = first;
            produce.info.slot = SlotIndex(first.info.slot.0 + u64::from(k));
            produce.info.begin = begin;
            produce.info.now = begin;
            produce.info.target = begin + PERIOD;
            produce.info.deadline = begin + PERIOD - LATCH_RESERVE;
            produce.info.kind = FrameKind::Content;
            step.run(&produce, begin)
        };
        let mut k = 1;
        while !matches!(run_slot(&mut step, k), StepOutcome::Clean) {
            k += 1;
            assert!(k < 120, "the window settles");
        }
        assert!(!step.container.accessibility_continuation_pending());
        let base = step.deferrals_total();

        armed.store(true, Ordering::SeqCst);
        // A resize re-lays the tree and moves bounds, so every subtree is
        // pending; the leaf's layout spends the step's budget.
        step.stage_geometry(
            WindowGeometry::from_logical_pixels(401, 300, 1.0),
            FullDamageReason::Resize,
        );
        assert!(matches!(
            run_slot(&mut step, k + 1),
            StepOutcome::Published { .. }
        ));
        assert!(!armed.load(Ordering::SeqCst), "the stall ran");
        assert!(
            step.container.accessibility_continuation_pending(),
            "the spent budget left subtrees to build"
        );
        assert!(
            step.has_deferred_work(),
            "a STATE wake is demand while subtrees are left"
        );
        assert_eq!(step.deferrals_total(), base + 1, "one deferral");

        assert!(
            matches!(run_slot(&mut step, k + 2), StepOutcome::Clean),
            "nothing else is pending: the continuation publishes nothing"
        );
        assert!(
            !step.container.accessibility_continuation_pending(),
            "the clean step built every subtree left"
        );
        assert!(!step.has_deferred_work());
        assert_eq!(
            step.deferrals_total(),
            base + 1,
            "the continuation defers nothing"
        );
    }

    #[test]
    fn a_native_period_change_is_reported_once() {
        // S-05: the link ticks at 120 Hz, the panel is set to a fixed
        // 60 Hz, then to 59.94 Hz, then back. The first tick only records
        // the period (the host read the display at create_window); each
        // change is reported on its first tick, and only then. A reading
        // one host tick (41 ns) off the one reported is the same mode: a
        // link with no held native period reports its cadence, which
        // wobbles by that much from tick to tick.
        let t120 = Duration::from_nanos(8_333_333);
        let t60 = Duration::from_nanos(16_666_666);
        let t60_wobble = t60 + Duration::from_nanos(41);
        let t59_94 = Duration::from_nanos(16_683_333);
        let mut reported = None;
        let reports: Vec<Option<Duration>> =
            [t120, t120, t60, t60_wobble, t60, t59_94, t59_94, t120, t120]
                .into_iter()
                .map(|native_period| {
                    let mut sent = None;
                    report_native_period(&mut reported, native_period, |native_period| {
                        sent = Some(native_period);
                        true
                    });
                    sent
                })
                .collect();
        assert_eq!(
            reports,
            [
                None,
                None,
                Some(t60),
                None,
                None,
                Some(t59_94),
                None,
                Some(t120),
                None
            ]
        );
        assert_eq!(reported, Some(t120));
    }

    /// The host's command queue can be full when a mode change reaches the
    /// link. The report must not be recorded then: later ticks carry the
    /// same period, so a recorded one would never be sent, and the host
    /// would keep the display of the old reading.
    #[test]
    fn a_refused_native_period_report_is_sent_again_on_the_next_tick() {
        let t120 = Duration::from_nanos(8_333_333);
        let t60 = Duration::from_nanos(16_666_666);
        let mut reported = Some(t120);
        let mut attempts = Vec::new();
        report_native_period(&mut reported, t60, |native_period| {
            attempts.push(native_period);
            false
        });
        assert_eq!(reported, Some(t120), "a refused report is not recorded");
        for _ in 0..2 {
            report_native_period(&mut reported, t60, |native_period| {
                attempts.push(native_period);
                true
            });
        }
        assert_eq!(
            attempts,
            [t60, t60],
            "the next tick sent it again, and only that one"
        );
        assert_eq!(reported, Some(t60));
    }

    #[test]
    fn the_ime_area_is_sent_when_the_caret_moves_by_a_whole_logical_pixel() {
        let caret = |x: f32| Some(Rect::from_xywh(x, 10.0, 1.0, 17.0));
        let mut sent = None;
        assert_eq!(
            ime_area_to_send(&mut sent, caret(20.2)),
            Some(ImeArea {
                x: 20,
                y: 10,
                width: 1,
                height: 17,
            }),
            "the first area is sent"
        );
        assert_eq!(
            ime_area_to_send(&mut sent, caret(20.4)),
            None,
            "a sub-pixel move keeps the area"
        );
        assert_eq!(
            ime_area_to_send(&mut sent, caret(21.0)).map(|area| area.x),
            Some(21),
            "a whole-pixel move is sent"
        );
        assert_eq!(
            ime_area_to_send(&mut sent, None),
            None,
            "no caret, nothing to send"
        );
        assert_eq!(
            sent.map(|area| area.x),
            Some(21),
            "and the area last sent is kept"
        );
    }

    #[test]
    fn confined_grab_is_skipped_on_macos() {
        assert_eq!(
            FrameStep::platform_supports_confined_grab(),
            !cfg!(target_os = "macos")
        );
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn ui_frame_timings_carry_the_scheduler_slot_and_link_boundaries() {
        use kui_frame::timings::{FrameStage, stamp_ns, timing_epoch};
        use kui_frame::{FrameInfo, FrameKind, SlotIndex};

        let base = timing_epoch() + Duration::from_secs(2);
        let at = |micros: u64| base + Duration::from_micros(micros);
        let info = FrameInfo {
            slot: SlotIndex(42),
            begin: at(0),
            now: at(200),
            target: at(8_333),
            deadline: at(6_833),
            period: Duration::from_micros(8_333),
            native_period: Duration::from_micros(8_333),
            kind: FrameKind::Content,
        };
        let mut input = crate::metrics::InputSpan::default();
        input.note(at(100), at(150));
        let ui = UiStageInstants {
            produce_start: at(200),
            step_start: at(230),
            rebuilt: at(260),
            laid_out: at(300),
            recorded: at(400),
        };
        let record = ui_frame_timings(7, &info, ui, input, 2);
        assert_eq!(record.frame_id, 7);
        assert_eq!(record.slot_index, 42);
        assert_eq!(record.link_timestamp, stamp_ns(at(0)));
        assert_eq!(record.link_target, stamp_ns(at(8_333)));
        assert_eq!(record.native_period_ns, 8_333_000);
        assert_eq!(
            record.stamp(FrameStage::ProduceStart),
            Some(stamp_ns(at(200)))
        );
        assert_eq!(
            record.step_start_ns,
            stamp_ns(at(230)),
            "the step's own start, after the event batch"
        );
        assert_eq!(record.stamp(FrameStage::Rebuilt), Some(stamp_ns(at(260))));
        assert_eq!(record.stamp(FrameStage::LaidOut), Some(stamp_ns(at(300))));
        assert_eq!(
            record.stamp(FrameStage::A11yDone),
            Some(stamp_ns(at(300))),
            "stamped at LaidOut since FW1'"
        );
        assert_eq!(record.deferred_items, 2);
        assert_eq!(record.stamp(FrameStage::Recorded), Some(stamp_ns(at(400))));
        assert_eq!(record.input_count, 1);
        assert_eq!(record.input_pickup_ns(), Some(50_000));
        assert_eq!(
            record.stamp(FrameStage::Published),
            None,
            "RenderThread::publish stamps Published"
        );
    }

    fn produce_of(
        kind: kui_frame::FrameKind,
        native_period: Duration,
        budget: Duration,
    ) -> Produce {
        let begin = Instant::now();
        Produce {
            info: kui_frame::FrameInfo {
                slot: kui_frame::SlotIndex(1),
                begin,
                now: begin,
                target: begin + native_period,
                deadline: begin + native_period,
                period: native_period,
                native_period,
                kind,
            },
            budget,
            latch: kui_frame::LatchPoint {
                at: begin,
                estimate: Duration::ZERO,
                reserve: Duration::ZERO,
            },
        }
    }

    /// FW1': the first frame runs under u_tr(T) (ADR-047 rule R2), every
    /// other frame under the scheduler's u(T). At T = 8 ms (computed):
    /// u_tr = 5,736,263 ns and u = 1,907,692 ns.
    #[test]
    fn a_first_frame_runs_under_the_transition_maximum() {
        use kui_frame::FrameKind;
        let period = Duration::from_millis(8);
        let steady = Duration::from_nanos(1_907_692);
        assert_eq!(
            step_budget(&produce_of(FrameKind::Initial, period, steady)),
            Duration::from_nanos(5_736_263)
        );
        for kind in [
            FrameKind::Input,
            FrameKind::Content,
            FrameKind::Animation,
            FrameKind::Resize,
        ] {
            assert_eq!(
                step_budget(&produce_of(kind, period, steady)),
                steady,
                "{kind:?}"
            );
        }
    }

    fn lane_item(lane: Lane) -> DeferredWork {
        DeferredWork::Lane {
            target: crate::interaction::ElementId::new(),
            lane,
        }
    }

    /// FW1' decision 19: a lane target re-armed in every step is reported
    /// once, in the step its run reaches `STALLED_DEFERRAL_RUN`.
    #[test]
    fn a_target_re_armed_in_every_step_is_reported_once_at_the_threshold() {
        let item = lane_item(Lane::Layout);
        let mut runs = DeferralRuns::default();
        for _ in 1..STALLED_DEFERRAL_RUN {
            assert_eq!(runs.note_step(&[item]), 0);
        }
        assert_eq!(runs.note_step(&[item]), 1, "the run reached the threshold");
        for _ in 0..STALLED_DEFERRAL_RUN {
            assert_eq!(runs.note_step(&[item]), 0, "reported once per run");
        }
        assert_eq!(runs.stalled(), 1);
    }

    /// A step that does not re-arm a target ends its run.
    #[test]
    fn a_step_that_does_not_re_arm_a_target_ends_its_run() {
        let item = lane_item(Lane::Rebuild);
        let mut runs = DeferralRuns::default();
        for _ in 0..3 {
            for _ in 1..STALLED_DEFERRAL_RUN {
                assert_eq!(runs.note_step(&[item]), 0);
            }
            assert_eq!(runs.note_step(&[]), 0, "a step without it ends the run");
        }
        assert_eq!(runs.stalled(), 0);
    }

    /// Two targets run apart, and a target deferred twice in one step
    /// counts once.
    #[test]
    fn targets_run_apart_and_a_repeat_in_one_step_counts_once() {
        let first = lane_item(Lane::Layout);
        let second = lane_item(Lane::Layout);
        let mut runs = DeferralRuns::default();
        for _ in 1..STALLED_DEFERRAL_RUN {
            assert_eq!(runs.note_step(&[first, first]), 0);
        }
        assert_eq!(
            runs.note_step(&[second, first, first]),
            1,
            "only the first target's run reached the threshold"
        );
        assert_eq!(runs.stalled(), 1);
    }

    /// Accessibility items are not counted: every emit makes progress
    /// (decision 10).
    #[test]
    fn accessibility_items_are_not_counted() {
        let mut runs = DeferralRuns::default();
        for _ in 0..=STALLED_DEFERRAL_RUN {
            assert_eq!(runs.note_step(&[DeferredWork::Accessibility]), 0);
        }
        assert_eq!(runs.stalled(), 0);
    }
}

/// The host calls a step makes reach the host only through the window's
/// host-call cell: the UI thread never makes one itself, so it never waits
/// on the main thread.
#[cfg(all(test, feature = "testing"))]
mod host_call_tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;

    use kui_frame::{Decision, FrameKind, ManualClock, TickArrival};
    use parking_lot::{Condvar, Mutex};
    use winit::window::CursorIcon;

    use super::super::host_calls::{HostCallSink, HostCallTarget, make_host_calls};
    use super::super::wake::WakeSlot;
    use super::super::window_task::window_scheduler;
    use super::*;
    use crate::component::{
        AnyView, EventTimestamp, InputEvent, InteractionModifiers, RectView, TextField,
    };
    use crate::input::{CursorStyle, MouseButton};
    use crate::window::WindowId;
    use crate::{DynView, Reactive, ReactiveContext};

    const PERIOD: Duration = Duration::from_nanos(8_333_333);

    /// A headless step on a manual clock, its first frame produced.
    struct Rig {
        step: FrameStep,
        clock: Arc<ManualClock>,
        first: Produce,
        start: Instant,
        slots: u32,
        _runtime: tokio::runtime::Runtime,
    }

    impl Rig {
        fn new(view: fn() -> Box<dyn AnyView>, cell: Arc<HostCallCell>) -> Self {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("test runtime");
            let container =
                ViewContainer::new(Box::new(view), runtime.handle().clone(), WakeSlot::new());
            let start = Instant::now();
            let clock = Arc::new(ManualClock::new(start));
            let mut step = FrameStep::headless(
                container,
                Size::new(800.0, 600.0),
                PERIOD,
                Arc::clone(&clock) as Arc<dyn Clock>,
            );
            step.host_calls = cell;
            let mut scheduler = window_scheduler(PERIOD, TickArrival::Punctual);
            let Decision::Produce(first) = scheduler.step(start) else {
                panic!("the window's scheduler asks for the first frame on its first step");
            };
            assert!(matches!(
                step.run(&first, start),
                StepOutcome::Published { .. }
            ));
            Self {
                step,
                clock,
                first,
                start,
                slots: 0,
                _runtime: runtime,
            }
        }

        /// Produce the next slot's frame, as a paint lane request forces it.
        fn frame(&mut self) -> StepOutcome {
            self.slots += 1;
            let at = self.start + PERIOD * self.slots;
            self.clock.set(at);
            let mut produce = self.first;
            produce.info.kind = FrameKind::Content;
            produce.info.begin = at;
            produce.info.now = at;
            produce.info.target = at + PERIOD;
            produce.info.deadline = at + PERIOD - kui_frame::LATCH_RESERVE;
            self.step.request(Lane::Paint);
            self.step.run(&produce, at)
        }

        /// One input event and the host sync after it, as the window task
        /// handles one.
        fn input(&mut self, event: InputEvent) {
            self.step.container.handle_input(event);
            self.step.sync_after_input();
        }
    }

    fn moved(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        }
    }

    fn click(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    fn release(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: false,
            x,
            y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    fn pointer_rect() -> Box<dyn AnyView> {
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .cursor(CursorStyle::Pointer),
        )
    }

    fn text_field() -> Box<dyn AnyView> {
        Box::new(Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(TextField::new(value).placeholder("Name"))
            })
        }))
    }

    /// Focus the rig's text field with a click; the frame after it lays the
    /// caret out.
    fn focus_the_field(rig: &mut Rig) {
        rig.input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
        rig.input(click(50.0, 20.0));
        rig.frame();
    }

    /// Counts the calls made on it; each would be a synchronous main-thread
    /// dispatch if the UI thread made it.
    #[derive(Default)]
    struct CountingTarget(AtomicU32);

    impl CountingTarget {
        fn take(&self) -> u32 {
            self.0.swap(0, Ordering::Relaxed)
        }

        fn note(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl HostCallTarget for CountingTarget {
        fn set_cursor(&self, _icon: CursorIcon) {
            self.note();
        }

        fn set_cursor_visible(&self, _visible: bool) {
            self.note();
        }

        fn set_cursor_grab(
            &self,
            _mode: CursorGrabMode,
        ) -> Result<(), winit::error::ExternalError> {
            self.note();
            Ok(())
        }

        fn set_ime_allowed(&self, _allowed: bool) {
            self.note();
        }

        fn set_ime_cursor_area(&self, _area: ImeArea) {
            self.note();
        }
    }

    /// A main thread stuck inside a winit call (AppKit busy): every call
    /// made on it waits until the test releases it.
    #[derive(Default)]
    struct BusyTarget {
        released: Mutex<bool>,
        changed: Condvar,
        entered: AtomicU32,
    }

    impl BusyTarget {
        fn wait(&self) {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let mut released = self.released.lock();
            while !*released {
                self.changed.wait(&mut released);
            }
        }

        fn release(&self) {
            *self.released.lock() = true;
            self.changed.notify_all();
        }
    }

    impl HostCallTarget for BusyTarget {
        fn set_cursor(&self, _icon: CursorIcon) {
            self.wait();
        }

        fn set_cursor_visible(&self, _visible: bool) {
            self.wait();
        }

        fn set_cursor_grab(
            &self,
            _mode: CursorGrabMode,
        ) -> Result<(), winit::error::ExternalError> {
            self.wait();
            Ok(())
        }

        fn set_ime_allowed(&self, _allowed: bool) {
            self.wait();
        }

        fn set_ime_cursor_area(&self, _area: ImeArea) {
            self.wait();
        }
    }

    /// Wakes a host on another thread through a channel.
    struct ChannelSink(Mutex<mpsc::Sender<()>>);

    impl HostCallSink for ChannelSink {
        fn queue(&self, _id: WindowId) {
            let _ = self.0.lock().send(());
        }
    }

    /// The host is stuck inside the first call the window's first frame
    /// handed it, and the window keeps producing: a pointer move that
    /// changes the cursor and the frames after it complete, and the newest
    /// cursor waits in the cell. A synchronous call would wait for the host
    /// here.
    #[test]
    fn host_calls_never_block_the_window_task() {
        let target = Arc::new(BusyTarget::default());
        let (wake_tx, woken) = mpsc::channel();
        let cell = Arc::new(HostCallCell::new(
            WindowId::next(),
            Arc::new(ChannelSink(Mutex::new(wake_tx))),
        ));
        // The host holds the cell weakly: the cell owns the wake sender, so
        // the host's loop ends once the window and the test drop the cell.
        let host = {
            let (cell, target) = (Arc::downgrade(&cell), Arc::clone(&target));
            std::thread::spawn(move || {
                while woken.recv().is_ok() {
                    if let Some(cell) = cell.upgrade() {
                        make_host_calls(cell.take(), &*target, WindowId::next());
                    }
                }
            })
        };
        let (done_tx, done) = mpsc::channel();
        let ui = {
            let (cell, target) = (Arc::clone(&cell), Arc::clone(&target));
            std::thread::spawn(move || {
                let mut rig = Rig::new(pointer_rect, cell);
                // The move is written only once the host is stuck inside the
                // first frame's call: written earlier, it would merge into
                // that call's take.
                let deadline = Instant::now() + Duration::from_secs(2);
                while target.entered.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                rig.input(moved(20.0, 20.0));
                let published =
                    (0..3).all(|_| matches!(rig.frame(), StepOutcome::Published { .. }));
                let _ = done_tx.send(published);
                rig
            })
        };
        let produced = done.recv_timeout(Duration::from_secs(2));
        let entered = target.entered.load(Ordering::SeqCst);
        // The host is still stuck: take as its next turn would.
        let waiting = cell.take();
        target.release();
        let rig = ui.join().expect("the window's thread ends");
        assert_eq!(
            produced,
            Ok(true),
            "the window produces while the main thread is busy"
        );
        assert_eq!(entered, 1, "the host was inside the first frame's call");
        assert_eq!(
            waiting.cursor,
            Some(CursorStyle::Pointer.to_winit()),
            "the cursor written meanwhile waits in the cell, for the host's next take"
        );
        drop(rig);
        drop(cell);
        host.join().expect("the host ends with its sink");
    }

    /// What one pointer move over a control that changes the cursor, and
    /// one frame step, cost the UI thread in host calls: none made on its
    /// own thread, so no synchronous main-thread dispatch. The calls are
    /// made when the host takes them.
    #[test]
    fn a_pointer_move_and_a_frame_step_make_no_synchronous_host_call() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        let target = CountingTarget::default();
        let mut rig = Rig::new(pointer_rect, Arc::clone(&cell));
        let first = target.take();
        let first_wakes = sink.wakes();
        make_host_calls(cell.take(), &target, WindowId::next());
        let first_made = target.take();

        rig.input(moved(20.0, 20.0));
        let pointer = target.take();
        let pointer_wakes = sink.wakes() - first_wakes;
        make_host_calls(cell.take(), &target, WindowId::next());
        let pointer_made = target.take();

        rig.frame();
        let frame = target.take();
        let frame_wakes = sink.wakes() - first_wakes - pointer_wakes;
        println!(
            "first frame step: {first} synchronous dispatches, {first_wakes} host wake, \
             {first_made} call made by the host"
        );
        println!(
            "pointer move into the Pointer-cursor rect: {pointer} synchronous dispatches, \
             {pointer_wakes} host wake, {pointer_made} call made by the host"
        );
        println!(
            "frame step after that move: {frame} synchronous dispatches, {frame_wakes} host wakes"
        );
        assert_eq!(
            (first, pointer, frame),
            (0, 0, 0),
            "the UI thread makes no host call itself"
        );
        assert_eq!(
            (first_made, pointer_made),
            (1, 1),
            "the host makes IME-allowed, then the cursor"
        );
        assert_eq!((first_wakes, pointer_wakes, frame_wakes), (1, 1, 0));
    }

    /// A click that focuses a text field hands the host IME-allowed before
    /// the window task reads its next event: the call is in the cell and
    /// the host woken when the click's host sync returns, with no frame in
    /// between. A host drain before its next event (at the start of a
    /// run-loop turn, or before a window event, as `AppHandler` does) so
    /// takes the click's IME state. A key that winit has already routed in
    /// the turn the click's wake arrived in is not covered.
    #[test]
    fn a_drain_before_the_next_event_takes_the_click_s_ime_state() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        let mut rig = Rig::new(text_field, Arc::clone(&cell));
        assert_eq!(cell.take().ime_allowed, Some(false), "IME starts off");
        let wakes = sink.wakes();

        rig.input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
        rig.input(click(50.0, 20.0));
        assert_eq!(sink.wakes(), wakes + 1, "the click woke the host");

        // The host drains before it handles its next event.
        let before_the_key = cell
            .take_if_queued()
            .expect("the click's calls are owed before any frame runs");
        assert_eq!(
            before_the_key.ime_allowed,
            Some(true),
            "the drain carries IME on: {before_the_key:?}"
        );
        assert!(
            cell.take().is_empty(),
            "the click's own wake, delivered later, finds nothing"
        );
    }

    /// A focused text field hands the host its caret after layout, after
    /// IME-allowed, and again only when the caret moves.
    #[test]
    fn the_caret_area_is_sent_after_layout_when_it_moves() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        let mut rig = Rig::new(text_field, Arc::clone(&cell));
        let _ = cell.take();
        rig.input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
        rig.input(click(50.0, 20.0));
        let clicked = cell.take();
        assert_eq!(clicked.ime_allowed, Some(true), "{clicked:?}");
        assert_eq!(
            clicked.ime_area, None,
            "input sends no area: the caret is placed by the frame's layout"
        );
        rig.frame();
        let focused = cell.take();
        let before = focused
            .ime_area
            .expect("the frame after focus hands the caret");
        assert_eq!(before.width, 1, "the caret is one logical pixel wide");

        rig.frame();
        assert!(cell.take().is_empty(), "an unmoved caret is not sent again");

        rig.input(InputEvent::ImeCommit {
            text: "abc".to_owned(),
            timestamp: EventTimestamp::now(),
        });
        rig.frame();
        let typed = cell.take();
        assert_eq!(
            typed.ime_allowed, None,
            "IME stays allowed and is not sent again"
        );
        let after = typed.ime_area.expect("the caret moved");
        assert!(
            after.x > before.x && after.y == before.y,
            "the area follows the caret: {before:?}, then {after:?}"
        );
    }

    /// A text field that a press outside it blurs, alone in the window.
    fn blurrable_field() -> Box<dyn AnyView> {
        Box::new(Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                let focused = ctx.focus(1);
                focused.blur_on_outside_press();
                Box::new(
                    TextField::new(value)
                        .placeholder("Name")
                        .focus_state(focused),
                )
            })
        }))
    }

    /// A field focused again after a blur hands the host its caret again,
    /// though the caret did not move: the host forgot it when IME went off.
    #[test]
    fn the_caret_area_is_sent_again_when_a_field_is_focused_again() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        let mut rig = Rig::new(blurrable_field, Arc::clone(&cell));
        let _ = cell.take();
        rig.input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
        rig.input(click(10.0, 15.0));
        rig.input(release(10.0, 15.0));
        rig.frame();
        let focused = cell.take();
        assert_eq!(focused.ime_allowed, Some(true), "{focused:?}");
        let area = focused.ime_area.expect("the first focus sends the caret");

        rig.input(click(50.0, 300.0));
        rig.input(release(50.0, 300.0));
        rig.frame();
        let blurred = cell.take();
        assert_eq!(blurred.ime_allowed, Some(false), "{blurred:?}");
        assert_eq!(blurred.ime_area, None, "{blurred:?}");

        rig.input(click(10.0, 15.0));
        rig.input(release(10.0, 15.0));
        rig.frame();
        let refocused = cell.take();
        assert_eq!(refocused.ime_allowed, Some(true), "{refocused:?}");
        assert_eq!(
            refocused.ime_area,
            Some(area),
            "the same caret is sent again: {refocused:?}"
        );
    }

    /// A produced frame finds the focused element once: the IME switch and
    /// the caret are read from one walk of the cached focus path.
    #[test]
    fn a_produced_frame_finds_the_focused_element_once() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        let mut rig = Rig::new(text_field, Arc::clone(&cell));
        focus_the_field(&mut rig);
        let _ = cell.take();
        let before = crate::view_host::focus_lookups();
        assert!(matches!(rig.frame(), StepOutcome::Published { .. }));
        assert_eq!(crate::view_host::focus_lookups() - before, 1);
    }

    /// A frame in which nothing about the cursor or the caret changed sends
    /// nothing and allocates nothing for it, while a text field is focused
    /// (the costliest case: the IME state and the caret are read).
    #[test]
    fn a_frame_in_which_nothing_changed_sends_nothing_and_allocates_nothing() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        let mut rig = Rig::new(text_field, Arc::clone(&cell));
        focus_the_field(&mut rig);
        rig.input(moved(52.0, 20.0));
        rig.frame();
        let _ = cell.take();
        let wakes = sink.wakes();

        for _ in 0..8 {
            assert!(matches!(rig.frame(), StepOutcome::Published { .. }));
        }
        assert_eq!(sink.wakes(), wakes, "eight unchanged frames wake no host");
        assert!(cell.take().is_empty(), "and write nothing");

        rig.step.apply_host_calls_after_layout();
        let before = crate::alloc_counter::thread_snapshot();
        rig.step.apply_host_calls_after_layout();
        let allocated = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            allocated.is_zero(),
            "the host sync of an unchanged frame allocates nothing: {allocated:?}"
        );
        assert_eq!(sink.wakes(), wakes);
    }
}
