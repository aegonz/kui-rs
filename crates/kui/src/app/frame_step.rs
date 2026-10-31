//! One production step of a window's frame loop (KUI v2 V1, Q06 cut 1).
//!
//! `FrameStep` owns everything a produced frame touches: the view container,
//! the render-thread handle, staged geometry, damage and present-mode riders,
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
use wgpu::PresentMode;
use winit::window::{CursorGrabMode, CursorIcon, Window};

use crate::damage::FullDamageReason;
use crate::event::wake_queue::HostSendError;
use crate::event::{AppCommand, AppCommandTx, WindowGeometry};
use crate::frame::{DeferredWork, WorkBudget};
use crate::layout::Size;
use crate::render::PendingWindowGeometry;
use crate::scene::SceneId;
use crate::view_host::ViewContainer;
use crate::window::{WindowId, WindowSessionId, set_focused_element};

#[cfg(feature = "testing")]
use super::frame_mailbox::FrameMailbox;
use super::render_thread::RenderThread;
#[cfg(feature = "testing")]
use crate::render::FrameSnapshot;

/// The winit calls a frame step makes.
///
/// winit 0.30 runs each off-main call synchronously on the main thread
/// (`MainThreadBound::get_on_main`), and that wait counts in the frame's UI
/// time, so every call site is deduplicated and profiled
/// (`kui::host_dispatch`).
pub trait WindowHost: Send + Sync {
    /// `Window::set_cursor`.
    fn set_cursor(&self, icon: CursorIcon);
    /// `Window::set_cursor_visible`.
    fn set_cursor_visible(&self, visible: bool);
    /// `Window::set_ime_allowed`.
    fn set_ime_allowed(&self, allowed: bool);
    /// `Window::set_cursor_grab`.
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError>;
}

impl WindowHost for Window {
    fn set_cursor(&self, icon: CursorIcon) {
        Self::set_cursor(self, icon);
    }

    fn set_cursor_visible(&self, visible: bool) {
        Self::set_cursor_visible(self, visible);
    }

    fn set_ime_allowed(&self, allowed: bool) {
        Self::set_ime_allowed(self, allowed);
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
        Self::set_cursor_grab(self, mode)
    }
}

/// The winit calls of a window that has none (`testing`): the headless
/// step and `LoopHarness` use it.
#[cfg(feature = "testing")]
pub(crate) struct NullHost;

#[cfg(feature = "testing")]
impl WindowHost for NullHost {
    fn set_cursor(&self, _icon: CursorIcon) {}

    fn set_cursor_visible(&self, _visible: bool) {}

    fn set_ime_allowed(&self, _allowed: bool) {}

    fn set_cursor_grab(&self, _mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
        Ok(())
    }
}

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
            timings.commit_frame(record);
        }
        snapshot.timings = kui_frame::timings::FrameTimings::default();
    }

    /// Clean a spent frame as the render loop cleans a consumed shell, and
    /// pool it.
    fn recycle(&self, mut spent: FrameSnapshot) {
        spent.pending_geometry = None;
        spent.present_mode = None;
        spent.force_full_damage = None;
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
    /// The window's id.
    pub(crate) id: WindowId,
    /// The app-facing session id.
    pub(crate) session_id: WindowSessionId,
    /// The winit calls (production: the window itself).
    pub(crate) host: Arc<dyn WindowHost>,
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
    id: WindowId,
    pub(super) session_id: WindowSessionId,
    /// The winit calls; each one is a synchronous main-thread dispatch.
    pub(super) host: Arc<dyn WindowHost>,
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
    /// A present-mode change (`DisplayCapsChanged`) for the next snapshot; the
    /// render thread reconfigures the surface before compositing.
    pub(super) pending_present_mode: Option<PresentMode>,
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
    /// The IME state last applied, so redundant `set_ime_allowed` calls are
    /// skipped. `None` until the first poll.
    ime_allowed_applied: Option<bool>,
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
            id: parts.id,
            session_id: parts.session_id,
            host: parts.host,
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
            pending_present_mode: None,
            requested: FrameDemand::EMPTY,
            input_consumed: false,
            retry_pending: false,
            activity: ActivityState::ACTIVE,
            last_reported_active_scene_id: None,
            reported_native_period: None,
            ime_allowed_applied: None,
            frame_id: 0,
            work_deadline: None,
            deferred: Vec::new(),
            deferrals_total: 0,
            deferral_runs: DeferralRuns::default(),
            clock: parts.clock,
            #[cfg(feature = "metrics")]
            timings: parts.timings,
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
        // an underclocked link does not loosen population (S-12).
        snapshot.render_budget =
            kui_frame::StageBudgets::for_period(info.native_period, kui_frame::LATCH_RESERVE)
                .render;
        // Render-thread surface and damage mutations ride the frame they
        // apply to, ordered against it with no separate channel.
        snapshot.pending_geometry = pending_geometry;
        snapshot.present_mode = self.pending_present_mode.take();
        snapshot.force_full_damage =
            full_damage_to_ride(pending_geometry.is_some(), self.pending_full_damage.take());
        self.requested = FrameDemand::EMPTY;
        self.input_consumed = false;
        self.retry_pending = false;
        #[cfg(feature = "metrics")]
        self.stamp_ui_frame(
            &mut snapshot,
            info,
            UiStageInstants {
                produce_start: now,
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
        StepOutcome::Published {
            frame_id: self.frame_id,
            ui: after_publish.saturating_duration_since(now),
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
            && self.pending_present_mode.is_none()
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

    /// Redraw-requesting input with event time `at` (the OS event time, or
    /// the receive time when the host had none; never the receive time of an
    /// OS-stamped event, which only the scheduler reads) was dequeued at
    /// `now`. The next frame must render, and with `metrics` it rides that
    /// frame's input-latency record, measured from `at`. Input taken while
    /// the window is occluded is not recorded: nothing presents it. The
    /// window task notes the link-slot demand.
    pub(crate) fn note_input(&mut self, at: Instant, now: Instant, occluded: bool) {
        self.input_consumed = true;
        #[cfg(feature = "metrics")]
        if !occluded {
            self.pending_input.note(at, now);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = (at, now, occluded);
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

    pub(crate) fn update_global_focus_snapshot(&self) {
        set_focused_element(self.session_id, self.container.focused_element());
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

    /// Apply cursor style, visibility, pointer grab and IME state when they
    /// changed. Deduplicated: each winit call is a synchronous main-thread
    /// dispatch.
    pub(crate) fn apply_cursor_if_changed(&mut self) {
        let interaction_state = self.container.interaction_state_mut();
        if interaction_state.cursor_changed() {
            let cursor_style = interaction_state.current_cursor();
            {
                profiling::scope!("kui::host_dispatch");
                self.host.set_cursor(cursor_style.to_winit());
            }
            interaction_state.acknowledge_cursor_change();
        }
        if interaction_state.cursor_visibility_changed() {
            let visible = interaction_state.is_cursor_visible();
            {
                profiling::scope!("kui::host_dispatch");
                self.host.set_cursor_visible(visible);
            }
            interaction_state.acknowledge_cursor_visibility_change();
        }
        self.apply_pointer_grab_if_changed();
        self.apply_ime_if_changed();
    }

    /// Mirror the focused element's text-input interest into the OS IME
    /// state (audit C-004). Enabled exactly while a text input is focused:
    /// without it the platform never delivers `Ime::*` events, and leaving
    /// it on globally swallows plain keystrokes into composition on some
    /// layouts.
    fn apply_ime_if_changed(&mut self) {
        let desired = self.container.focused_element_accepts_text_input();
        if self.ime_allowed_applied != Some(desired) {
            profiling::scope!("kui::host_dispatch");
            self.host.set_ime_allowed(desired);
            self.ime_allowed_applied = Some(desired);
        }
    }

    /// Apply the OS-level pointer grab when it changed: `Confined` on
    /// Windows and X11, skipped on macOS (AppKit tracks drags past the edge,
    /// and its only mode, `Locked`, freezes the cursor mid-drag) and Wayland
    /// (only the wrong-semantics `Locked` exists). Failures are logged and
    /// never block dispatch.
    fn apply_pointer_grab_if_changed(&mut self) {
        let interaction_state = self.container.interaction_state_mut();
        if !interaction_state.pointer_grab_changed() {
            return;
        }
        let grab = interaction_state.is_pointer_grab_active();
        interaction_state.acknowledge_pointer_grab_change();
        if !Self::platform_supports_confined_grab() {
            return;
        }
        let mode = if grab {
            CursorGrabMode::Confined
        } else {
            CursorGrabMode::None
        };
        profiling::scope!("kui::host_dispatch");
        if let Err(err) = self.host.set_cursor_grab(mode) {
            tracing::warn!(
                ?err,
                grab,
                window_id = ?self.id,
                "set_cursor_grab failed; drag continues inside window only"
            );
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

    /// Rebuild → layout → cursor, focus and scene sync. Returns whether the
    /// tree or an overlay changed (the accessibility gate's input) and the
    /// instants after rebuild and after layout. Accessibility is built
    /// after publish ([`Self::emit_accessibility`], FW1').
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
        // after path or layout changes: apply the pending OS update here,
        // without resolving the cursor a second time.
        self.apply_cursor_if_changed();
        self.update_global_focus_snapshot();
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

    /// Focus, scene and cursor sync after an input event.
    pub(crate) fn sync_after_input(&mut self) {
        self.update_global_focus_snapshot();
        self.sync_active_scene_state();
        self.apply_cursor_if_changed();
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
    /// main thread: frames publish into a [`CaptureSink`], winit calls go
    /// to a null host, and main-thread commands fail as `Closed`, which the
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
            id: WindowId::next(),
            session_id,
            host: Arc::new(NullHost),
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

/// A step's work budget (FW1'): u(T) of the frame's native period as the
/// scheduler sized it (`Produce::budget`, ADR-047 rule R1), or the
/// transition maximum u_tr(T) for a window's first frame (rule R2).
///
/// u_tr uses the default m, [`LATCH_RESERVE`]: every kui host configures
/// its scheduler with it (the window task and HA1's `window_scheduler`), so
/// R1 and R2 see the same m, as the snapshot's render budget does. A host
/// that configures a larger m passes it here through `FrameStepParts`.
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
    record.set_link(info.begin, info.target);
    record.set_stamp(FrameStage::ProduceStart, ui.produce_start);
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
    /// would keep the present mode of the old reading.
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
            rebuilt: at(260),
            laid_out: at(300),
            recorded: at(400),
        };
        let record = ui_frame_timings(7, &info, ui, input, 2);
        assert_eq!(record.frame_id, 7);
        assert_eq!(record.slot_index, 42);
        assert_eq!(record.link_timestamp, stamp_ns(at(0)));
        assert_eq!(record.link_target, stamp_ns(at(8_333)));
        assert_eq!(
            record.stamp(FrameStage::ProduceStart),
            Some(stamp_ns(at(200)))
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
