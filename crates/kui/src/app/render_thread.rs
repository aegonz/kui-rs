//! Per-window render thread: owns the [`Compositor`] and presents frames.
//!
//! The UI thread produces [`FrameSnapshot`]s and hands them off via a
//! latest-wins [`FrameMailbox`] without blocking on the GPU. This dedicated
//! `std::thread` runs at user-interactive QoS and, per publication, waits,
//! applies pending surface riders (present mode, resize), takes the newest
//! snapshot, applies its forced full damage and diffs its damage, acquires a
//! drawable only if the screen changes, takes again so a newer snapshot
//! replaces it, and renders and presents unless the damage is empty
//! (V1-D12, V1-D14, A9).
//! For each present whose call returned it stores the frame's render cost
//! and its presented feedback on the window's wake slot, for the
//! FrameScheduler; neither store wakes the window task. Waiting on the
//! mailbox means zero CPU between frames; the loop exits cleanly when the
//! mailbox is shut down.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wgpu::PresentMode;

use crate::damage::FullDamageReason;
use crate::event::WindowGeometry;
use crate::graphics::{CompositeCheck, Compositor, SurfaceFrameOutcome, SurfaceFrameStatus};
use crate::layout::Size;
use crate::render::{FrameSnapshot, RenderDeferrals};
use crate::style::Color;

use super::frame_mailbox::{FrameMailbox, HoldEnd, Publication, SurfaceRiders};
use super::wake::{WakeReason, WakeSlot};

/// Where this window's render thread commits finished FrameTimings records
/// (KUI v2 V0). It is zero-sized without the `metrics` feature. The default
/// value observes nothing, which render-loop tests use.
#[derive(Clone, Default)]
pub(crate) struct RenderTimings {
    #[cfg(feature = "metrics")]
    sink: Option<Arc<crate::metrics::WindowTimings>>,
}

impl RenderTimings {
    /// Commit records into `sink`, the window's registered timings.
    #[cfg(feature = "metrics")]
    pub(crate) fn observing(sink: Arc<crate::metrics::WindowTimings>) -> Self {
        Self { sink: Some(sink) }
    }

    #[cfg(feature = "metrics")]
    fn sink(&self) -> Option<&crate::metrics::WindowTimings> {
        self.sink.as_deref()
    }
}

/// Handle to a spawned render thread plus the producer end of its mailbox.
///
/// The UI thread holds this in place of the [`Compositor`] (which now lives
/// on the render thread). It publishes frames via [`Self::publish`] and tears
/// the thread down via [`Self::shutdown_and_join`] at window close.
pub struct RenderThread {
    mailbox: Arc<FrameMailbox>,
    handle: Option<JoinHandle<()>>,
    /// Commits the FrameTimings of frames displaced in the mailbox.
    #[cfg(feature = "metrics")]
    timings: RenderTimings,
}

/// Spawn a render thread named `name` that runs `body` at user-interactive
/// QoS (V1-D16, ADR-047 rule 6).
///
/// The class is set from inside the new thread, before `body` runs, because
/// macOS applies it to the calling thread only. A platform without QoS
/// classes keeps its default scheduling and logs at debug. It marks the
/// thread as a [`FramePath::Render`](crate::metrics::counters::FramePath)
/// thread before `body` runs.
fn spawn_render_thread(
    name: String,
    body: impl FnOnce() + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name(name).spawn(move || {
        if let Err(error) = kui_frame::qos::set_current_thread_user_interactive() {
            tracing::debug!(%error, "render thread keeps its default QoS class");
        }
        // A compile or a font-match scan on this thread is a frame-path one
        // (ADR-047 rule 5).
        crate::metrics::counters::FramePath::Render.mark_current_thread();
        body();
    })
}

/// The window's Paint-frame request: a pipeline or glyph that lands after
/// this window skipped a primitive asks for one frame.
fn paint_request(wake: &Arc<WakeSlot>) -> crate::render::Repaint {
    let wake = Arc::clone(wake);
    crate::render::Repaint::new(move || wake.signal(WakeReason::PAINT))
}

impl RenderThread {
    /// Spawn the render thread, moving `compositor` onto it.
    ///
    /// Must be called after main-thread surface creation; the compositor
    /// crosses to the thread exactly once here. `window_id` only names the
    /// thread. The render thread signals `wake` with `RETRY` after a
    /// transiently skipped present and records each submitted frame's render
    /// cost on it. `timings` receives one FrameTimings record per published
    /// frame. It also installs the window's Paint-frame request on the
    /// renderer.
    ///
    /// With `first_present_held` the thread requests no drawable and
    /// presents nothing until the host calls
    /// [`FirstPresentRelease::window_visible`]: a new macOS window, which
    /// wgpu refuses a drawable until the system reports it visible.
    pub(crate) fn spawn(
        mut compositor: Compositor,
        window_id: impl std::fmt::Debug,
        wake: Arc<WakeSlot>,
        timings: RenderTimings,
        first_present_held: bool,
    ) -> Self {
        compositor.set_repaint(paint_request(&wake));
        Self::spawn_holding(compositor, window_id, wake, timings, first_present_held)
    }

    /// [`Self::spawn`] for any presenter, never held (tests).
    #[cfg(test)]
    pub(crate) fn spawn_with<P: PresentFrame + Send + 'static>(
        presenter: P,
        window_id: impl std::fmt::Debug,
        wake: Arc<WakeSlot>,
        timings: RenderTimings,
    ) -> Self {
        Self::spawn_holding(presenter, window_id, wake, timings, false)
    }

    /// [`Self::spawn`] for any presenter (the `testing` loop harness uses a
    /// counting presenter).
    pub(crate) fn spawn_holding<P: PresentFrame + Send + 'static>(
        presenter: P,
        window_id: impl std::fmt::Debug,
        wake: Arc<WakeSlot>,
        timings: RenderTimings,
        first_present_held: bool,
    ) -> Self {
        let mailbox = Arc::new(FrameMailbox::with_first_present_held(first_present_held));
        let consumer = Arc::clone(&mailbox);
        #[cfg(feature = "metrics")]
        let loop_timings = timings.clone();
        #[cfg(not(feature = "metrics"))]
        let loop_timings = timings;
        let handle = spawn_render_thread(format!("kui-render-{window_id:?}"), move || {
            render_loop(presenter, &consumer, &wake, &loop_timings);
        })
        .expect("spawn render thread");
        Self {
            mailbox,
            handle: Some(handle),
            #[cfg(feature = "metrics")]
            timings,
        }
    }

    /// Publish a frame to the render thread (latest-wins, never blocks).
    ///
    /// A displaced unconsumed frame's shell goes straight back to the
    /// mailbox's recycling pool (audit C7) — its riders were folded into
    /// the survivor inside [`FrameMailbox::publish`], so it returns
    /// rider-clean. With `metrics`, this stamps the frame's `Published`
    /// stage, and a displaced frame's FrameTimings record is committed as
    /// `Overwritten` and reset before its shell is recycled. That record
    /// keeps the frame's consumed input, which `FrameMailbox::publish` has
    /// also folded into the survivor.
    #[inline]
    pub fn publish(&self, snapshot: FrameSnapshot) {
        crate::metrics::startup::StartupTimeline::global()
            .stamp(crate::metrics::startup::StartupStage::FirstPublish);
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
        // `Ok(None)`: nothing was displaced. `Err(snapshot)`: shutdown is
        // latched, so the mailbox rejected the frame. It is not a
        // publication: it was never counted as published, and the render
        // thread will never dequeue it. With `metrics`, its FrameTimings
        // record is therefore intentionally dropped with it, not committed:
        // it has no terminal outcome.
        if let Ok(Some(displaced)) = self.mailbox.publish(snapshot, crate::metrics::metrics()) {
            #[cfg(feature = "metrics")]
            let displaced = retire_displaced(&self.timings, displaced);
            self.mailbox.recycle_shell(displaced);
        }
    }

    /// Take a recycled snapshot shell for the next recording, if one is
    /// pooled (audit C7).
    #[inline]
    pub fn take_shell(&self) -> Option<FrameSnapshot> {
        self.mailbox.take_shell()
    }

    /// The host's handle that releases this window's first present.
    pub(crate) fn first_present_release(&self) -> FirstPresentRelease {
        FirstPresentRelease(Arc::clone(&self.mailbox))
    }

    /// Signal shutdown and join the render thread.
    ///
    /// Idempotent across the join: if the thread already exited (e.g. it
    /// panicked), `join` returns its result and we log a panic but never
    /// re-panic or deadlock. A second call is a no-op (the handle is taken).
    ///
    /// A publication pending at shutdown is still presented before the
    /// thread exits, and its presented feedback is still stored on the wake
    /// slot. Nobody reads that feedback: the window task has left its loop.
    pub fn shutdown_and_join(&mut self) {
        self.mailbox.shutdown();
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            tracing::error!("render thread panicked before clean shutdown");
        }
    }
}

impl Drop for RenderThread {
    /// Safety net: if `WindowTask::run` exited without an explicit
    /// `shutdown_and_join` (e.g. a panic unwound through it), still wake and
    /// join the render thread so it never leaks or blocks forever in
    /// `wait_for_publication_within`.
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// What the host holds to let a new window's render thread present
/// ([`RenderThread::spawn`] with `first_present_held`).
///
/// The render thread builds nothing itself while held: the window's first
/// frame is built and published on its UI thread at once, and the render
/// thread waits with it in the mailbox, taking nothing, until the system
/// reports the window visible. The host calls [`Self::window_visible`] on the
/// main thread when that report arrives, before it forwards the report to the
/// window's UI thread, so the frame already built is presented with no
/// UI-thread work. A mailbox that is not held ignores the call.
#[derive(Clone)]
pub(crate) struct FirstPresentRelease(Arc<FrameMailbox>);

impl FirstPresentRelease {
    /// The system reported the window visible. One lock of the mailbox and,
    /// the first time only, a condvar notify; never waits for the render
    /// thread.
    pub(crate) fn window_visible(&self) {
        self.0.release_first_present();
    }

    /// The system reported the window visible while a geometry change is
    /// still to be built: the hold stays until the window task releases it
    /// after publishing the frame at the new geometry, or until the
    /// backstop (`HELD_REPORT_BACKSTOP`) passes.
    pub(crate) fn window_visible_after_geometry(&self) {
        self.0.report_visible_held();
    }

    /// The window task stopped waiting for the first visibility report:
    /// the frame now held is stale by the time the window is shown, and the
    /// render thread presents a newer one instead.
    pub(crate) fn held_frame_stale(&self) {
        self.0.mark_held_frame_stale();
    }

    /// How often the render thread has waited for this release
    /// (`FrameMailbox::shown_waits`, `testing`).
    #[cfg(feature = "testing")]
    pub(crate) fn waits(&self) -> u32 {
        self.0.shown_waits()
    }
}

/// The main thread's half of a new window's held first present: the host
/// and the test harness both decide through it. A size or scale change
/// reported before the window is visible makes the visible report leave
/// the release to the window task (the held frame has the old geometry);
/// a report of the geometry the frame was built at changes nothing.
#[derive(Default)]
pub(crate) struct FirstPresentHold {
    held: Option<(FirstPresentRelease, WindowGeometry)>,
    geometry_changed: bool,
}

impl FirstPresentHold {
    /// Hold `release`, for a first frame built at `built_at`.
    pub(crate) fn new(release: Option<FirstPresentRelease>, built_at: WindowGeometry) -> Self {
        Self {
            held: release.map(|release| (release, built_at)),
            geometry_changed: false,
        }
    }

    /// A resize or scale change reached the window.
    pub(crate) fn note_geometry(&mut self, geometry: WindowGeometry) {
        if let Some((_, built_at)) = &self.held
            && (geometry.physical_size() != built_at.physical_size()
                || geometry.scale_factor != built_at.scale_factor)
        {
            self.geometry_changed = true;
        }
    }

    /// The system reported the window occluded or not. The first visible
    /// report releases the hold, or, after a geometry change, reports it
    /// held for the window task to release; it returns which. Later
    /// reports take no lock and return `None`.
    pub(crate) fn note_occluded(&mut self, occluded: bool) -> Option<bool> {
        if occluded {
            return None;
        }
        let (release, _) = self.held.take()?;
        let rebuild = std::mem::take(&mut self.geometry_changed);
        if rebuild {
            release.window_visible_after_geometry();
        } else {
            release.window_visible();
        }
        tracing::debug!(target: "kui::first_present", rebuild, "first visible report");
        Some(rebuild)
    }
}

/// Seam between the render loop and the GPU present path.
///
/// Production passes the [`Compositor`]; tests inject a scripted presenter
/// so the loop's skip-recovery policy is testable without a GPU surface.
pub(crate) trait PresentFrame {
    /// Apply the pending publication's surface riders before the acquire.
    ///
    /// Present mode, then resize (V1-D12). A configure drops any held
    /// drawable, so applying them after the acquire would waste it and
    /// block again with the frame already chosen. Test presenters keep the
    /// no-op.
    fn apply_surface_riders(&mut self, _riders: SurfaceRiders) {}

    /// Acquire the drawable for a checked frame whose composite changes the
    /// screen; the loop then takes the newest publication again (V1-D12,
    /// A9). Under Fifo this blocks until the swapchain frees a drawable. A
    /// failed acquire is remembered and decides the frame's outcome.
    fn acquire(&mut self) {}

    /// Check whether `snapshot`'s composite changes the screen (A9): the
    /// frame the loop took, before the acquire, or a publication that
    /// replaces it, after the acquire. The compositor applies the riders
    /// still on the snapshot and its forced damage, then diffs. The diff
    /// uses no drawable: a check after the acquire leaves the held one in
    /// place, unless a rider still on the snapshot drops it. `Identical`:
    /// the loop acquires nothing and `present_frame` skips the frame. Test
    /// presenters keep the default: every frame changes the screen.
    fn check(&mut self, _snapshot: &mut FrameSnapshot) -> CompositeCheck {
        CompositeCheck::Changed
    }

    /// A checked snapshot that a newer publication replaced after the
    /// acquire (A9): release what its check left behind. Its damage stays
    /// for the newer frame.
    fn retire_checked(&mut self, _snapshot: &FrameSnapshot) {}

    /// Take what the renderer deferred in the frame just submitted.
    /// The render loop calls it for a submitted frame only. Test presenters
    /// defer nothing unless scripted to.
    fn take_render_deferrals(&mut self) -> RenderDeferrals {
        RenderDeferrals::default()
    }

    /// Present one checked snapshot, returning the surface frame status.
    /// After an `Identical` check it must skip without an acquire.
    ///
    /// Takes the snapshot mutably (audit C-017): the compositor's
    /// sparse-damage path may splice damage clears into the frame's own
    /// primitive buffer. The snapshot is spent after the call — the
    /// loop recycles it as a rider-clean shell either way.
    fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome;

    /// Hand each drawable reading that arrived since the last call to
    /// `each`, and return how many the layer's ring dropped unread. Test
    /// presenters report none unless scripted to.
    fn drain_presented(&mut self, _each: impl FnMut(crate::graphics::DrawablePresented)) -> u64 {
        0
    }

    /// The surface's present mode, which the display depth belongs to.
    /// Test presenters have none unless scripted to.
    fn present_mode(&self) -> Option<PresentMode> {
        None
    }

    /// The surface's frame latency, which the learned reserve is kept for
    /// with the display. Test presenters have 0 unless scripted to.
    fn frame_latency(&self) -> u32 {
        0
    }

    /// The frames whose GPU sentinels finished since the last present, and
    /// the costs lost meanwhile (`metrics`). The loop reads them on its
    /// timed wake after a burst. Test presenters have none unless scripted
    /// to.
    #[cfg(feature = "metrics")]
    fn collect_gpu_completions(&mut self) -> crate::graphics::GpuCompletions {
        crate::graphics::GpuCompletions::EMPTY
    }

    /// Move finished GPU frame timings into `out` (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    fn drain_gpu_frame_timings(&mut self, _out: &mut Vec<kui_frame::timings::GpuFrameTiming>) {}

    /// Whether GPU pass timing is active for this presenter (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
        crate::metrics::GpuTimingStatus::NotCompiled
    }
}

/// Monotonic time seam for the render thread's render cost and, with
/// `metrics`, its latency accounting.
///
/// Production uses [`Instant::now`]; tests provide exact scripted instants so
/// cost and latency contracts never depend on sleeps or scheduler timing.
trait FrameClock {
    fn now(&self) -> Instant;
}

struct SystemFrameClock;

struct ActiveRenderThreadGuard<'a> {
    metrics: &'a crate::metrics::MetricsCollector,
}

impl<'a> ActiveRenderThreadGuard<'a> {
    #[inline]
    fn new(metrics: &'a crate::metrics::MetricsCollector) -> Self {
        metrics.inc_active_render_threads();
        Self { metrics }
    }
}

impl Drop for ActiveRenderThreadGuard<'_> {
    fn drop(&mut self) {
        self.metrics.dec_active_render_threads();
    }
}

impl FrameClock for SystemFrameClock {
    #[inline]
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// What [`check_one_frame`], [`present_checked`] and [`apply_riders`]
/// drive. Production passes the [`Compositor`]; tests pass a recorder, so
/// the rider order and a frame's call sequence are testable without a GPU
/// surface.
trait FrameTarget {
    /// [`Compositor::reconfigure_present_mode`].
    fn reconfigure_present_mode(&mut self, mode: PresentMode, viewport: Size);

    /// [`Compositor::resize`].
    fn resize(
        &mut self,
        physical_width: u32,
        physical_height: u32,
        logical_size: Size,
        reason: FullDamageReason,
    );

    /// [`Compositor::mark_full_damage`].
    fn mark_full_damage(&mut self, size: Size, reason: FullDamageReason);

    /// [`Compositor::set_background`].
    fn set_background(&mut self, background: Color);

    /// [`Compositor::check`].
    fn check_damage(&mut self, snapshot: &FrameSnapshot) -> CompositeCheck;

    /// [`Compositor::render_checked`].
    fn render_checked(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome;

    /// [`Compositor::on_frame_submitted`].
    fn on_frame_submitted(&mut self, status: SurfaceFrameStatus);
}

impl FrameTarget for Compositor {
    fn reconfigure_present_mode(&mut self, mode: PresentMode, viewport: Size) {
        Compositor::reconfigure_present_mode(self, mode, viewport);
    }

    fn resize(
        &mut self,
        physical_width: u32,
        physical_height: u32,
        logical_size: Size,
        reason: FullDamageReason,
    ) {
        Compositor::resize(self, physical_width, physical_height, logical_size, reason);
    }

    fn mark_full_damage(&mut self, size: Size, reason: FullDamageReason) {
        Compositor::mark_full_damage(self, size, reason);
    }

    fn set_background(&mut self, background: Color) {
        Compositor::set_background(self, background);
    }

    fn check_damage(&mut self, snapshot: &FrameSnapshot) -> CompositeCheck {
        Compositor::check(self, snapshot)
    }

    fn render_checked(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        Compositor::render_checked(self, snapshot)
    }

    fn on_frame_submitted(&mut self, status: SurfaceFrameStatus) {
        Compositor::on_frame_submitted(self, status);
    }
}

impl PresentFrame for Compositor {
    fn apply_surface_riders(&mut self, riders: SurfaceRiders) {
        apply_riders(self, riders);
    }

    fn acquire(&mut self) {
        Compositor::acquire(self);
    }

    fn check(&mut self, snapshot: &mut FrameSnapshot) -> CompositeCheck {
        check_one_frame(self, snapshot)
    }

    fn retire_checked(&mut self, snapshot: &FrameSnapshot) {
        Compositor::retire_checked(self, snapshot);
    }

    fn take_render_deferrals(&mut self) -> RenderDeferrals {
        Compositor::take_render_deferrals(self)
    }

    fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        present_checked(self, snapshot)
    }

    fn drain_presented(&mut self, each: impl FnMut(crate::graphics::DrawablePresented)) -> u64 {
        Compositor::drain_presented(self, each)
    }

    fn present_mode(&self) -> Option<PresentMode> {
        Some(Compositor::present_mode(self))
    }

    fn frame_latency(&self) -> u32 {
        Compositor::frame_latency(self)
    }

    #[cfg(feature = "metrics")]
    fn collect_gpu_completions(&mut self) -> crate::graphics::GpuCompletions {
        Compositor::collect_gpu_completions(self)
    }

    #[cfg(feature = "gpu-timing")]
    fn drain_gpu_frame_timings(&mut self, out: &mut Vec<kui_frame::timings::GpuFrameTiming>) {
        Compositor::drain_gpu_frame_timings(self, out);
    }

    #[cfg(feature = "gpu-timing")]
    fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
        Compositor::gpu_timing_status(self)
    }
}

/// Render-thread main loop: park for a snapshot, present it, repeat.
///
/// With `metrics`, every publication receives exactly one terminal outcome:
/// mailbox overwrite, replacement after the acquire (A9), returned present
/// submission, pre-submission surface failure, or identical-composite skip
/// (V1-D14). A replaced frame records `Overwritten`, as a mailbox overwrite
/// does, but the collector counts it with the last two, under
/// `record_present_submission_failure`; those differ in the frame's
/// `FrameOutcome`. Every outcome but the mailbox overwrite also counts a
/// [`kui_frame::SlotOutcome`] on the window's timings: `Replaced`,
/// `Produced` for a returned present, or the skip's own outcome. A
/// returned [`wgpu::Queue::present`] call contributes a
/// publish-to-present-submission sample when its monotonic timestamp exists.
/// This is only a scheduling boundary; WGPU exposes no portable compositor or
/// display-completion callback, so KUI does not claim input-to-photon latency.
///
/// In every build, each returned present submission carries its render cost
/// in its presented feedback on `wake` ([`WakeSlot::presented`],
/// [`kui_frame::RenderCost`]): the stage cost `r` of the window's late
/// latch, the check plus the time from the end of the selection to the
/// present call's return, with that present call's own length beside it.
/// Three things are never in it.
/// The rider configure and the acquire wait fall outside the timed check
/// and before the end of the selection. The renderer's finalisation and
/// the damage lifecycle follow the present call, so `r` ends at the
/// instant the outcome carries, not when `present_frame` returns. And a
/// frame checked with a rider still on it (below) configures inside its
/// check (and, when the loop took it after the acquire, acquires again
/// inside its present), so it records no cost at all. Every returned
/// present, a rider frame's included, stores its outcome's GPU cost sample
/// on `wake` ([`WakeSlot::note_gpu_cost`]). A returned present also
/// stores `kui_frame::Presented` on `wake` (V1-D12): "presented" means the
/// present call returned, a lower bound on when the frame is shown. No
/// store wakes the window task, which reads the feedback and the costs at
/// the top of its next iteration.
///
/// A returned present also takes the render work its renderer deferred
/// ([`PresentFrame::take_render_deferrals`]). Work that can never
/// fit r(T) is counted on `wake` before the presented store
/// ([`WakeSlot::note_deferral_suppressed`]) and re-arms nothing. Work that
/// fits a later frame, whose region the compositor left in the damage,
/// signals `WakeReason::DEFERRED` after the store (ADR-047 rule 2).
///
/// Each iteration waits for a publication and applies its pending surface
/// riders (present mode, then resize). It then takes the newest publication
/// ([`select_newest`]); a rider published during that configure is applied
/// before the take, with no drawable held, and after [`LATE_RIDER_ROUNDS`]
/// such rounds the newest is taken with its rider still on it, which its
/// check applies before the acquire. It checks the frame's composite
/// and acquires a drawable only if the composite changes the screen: an
/// identical one goes straight to `present_frame`, which skips it without
/// an acquire (A9, `design.md` §3). After the acquire it takes again
/// ([`check_and_acquire`]). A publication that landed during the acquire
/// replaces the checked frame, which retires ([`replace`]); a rider
/// published during the acquire is applied and the drawable acquired
/// again, and the publication it rode, or a newer one that landed during
/// the re-acquire, replaces the checked frame. After [`LATE_RIDER_ROUNDS`]
/// such rounds, a rider still pending rides the newest snapshot: its check
/// applies it, which drops the held drawable, and the composite
/// re-acquires once. Forced full damage is applied before each check. A
/// `Skipped` status retains damage (via
/// [`Compositor::on_frame_submitted`]); a *transient* skip (lost/outdated
/// swap chain, acquire timeout, validation failure) additionally signals
/// `WakeReason::RETRY` — the skipped frame was already consumed from the
/// mailbox and its demand was spent when it was produced, so without the
/// signal nothing would ever re-present the dropped content on an idle
/// scene. It signals on every transient skip, and the window task paces the
/// re-produce (H-3, `RetryBackoff`): the first failure of a run is retried
/// at once, a repeat backs off to one retry per 32 native periods, so a
/// persistent failure cannot storm the producer, and a retry that fails
/// again is retried until a present succeeds, the window is occluded or it
/// closes. Occlusion skips after the first present never signal — the UI
/// thread stops producing while occluded, and the un-occlude event
/// re-renders with full damage. Before it, an occlusion skip signals too:
/// wgpu refuses a new window's first drawable until the system reports the
/// window visible, and the first acquire can race that report. An
/// identical-composite skip (V1-D14, A9) acquired, rendered and presented
/// nothing because nothing changed. It is not a failure: it never signals
/// and it has no damage to retain. Exits when the mailbox is shut down and
/// its slot is empty.
fn render_loop(
    presenter: impl PresentFrame,
    mailbox: &FrameMailbox,
    wake: &WakeSlot,
    timings: &RenderTimings,
) {
    render_loop_with_clock(
        presenter,
        mailbox,
        wake,
        &SystemFrameClock,
        crate::metrics::metrics(),
        timings,
    );
}

/// A submitted frame's render cost `r` and the present call inside it, or
/// `None` without a `render_started_at` (no render stage, or a time that
/// is not a render cost).
///
/// `r` ends when the present call returned, the instant the outcome already
/// carries: `present_frame` returns later, after the renderer's finalisation
/// and the damage lifecycle, which are not on the frame's path to the
/// screen. Only a scripted presenter gives no instant, and only then is the
/// clock read. The present call, inside `r`, is also inside the GPU cost
/// measured from the submit's return: the window task subtracts it from
/// that cost.
fn submitted_render_cost(
    render_started_at: Option<Instant>,
    check_cost: Duration,
    outcome: &SurfaceFrameOutcome,
    clock: &impl FrameClock,
) -> Option<kui_frame::RenderCost> {
    let render_started_at = render_started_at?;
    let rendered_at = outcome.present_returned_at().unwrap_or_else(|| clock.now());
    Some(kui_frame::RenderCost {
        render: check_cost + rendered_at.saturating_duration_since(render_started_at),
        present_call: outcome.present_call(),
    })
}

/// Wait, once, for a held first present to end (`held`, cleared here):
/// `true` once the window is shown and a frame is pending to present, or
/// when nothing is held; `false` when it closed first. Then the pending
/// frame ends here, with no drawable and no retry for a task going away.
fn wait_until_shown(
    held: &mut bool,
    mailbox: &FrameMailbox,
    presenter: &mut impl PresentFrame,
    metrics: &crate::metrics::MetricsCollector,
    timings: &RenderTimings,
) -> bool {
    if !std::mem::take(held) {
        return true;
    }
    let shown = match mailbox.wait_until_shown() {
        HoldEnd::Shown => true,
        HoldEnd::Stale(stale) => {
            // The frame built before the window task stopped waiting:
            // configure the surface from its riders, then present the frame
            // the report itself produces.
            presenter.apply_surface_riders(mailbox.take_surface_riders());
            mailbox.wait_past_stale(stale)
        }
        HoldEnd::Shutdown => false,
    };
    if !shown {
        retire_unshown(mailbox, metrics, timings);
    }
    shown
}

/// End a window's pending first frame without presenting it: the window
/// closed before it was shown. Its publication is terminal, as a skip's is.
fn retire_unshown(
    mailbox: &FrameMailbox,
    metrics: &crate::metrics::MetricsCollector,
    timings: &RenderTimings,
) {
    let Some(mut snapshot) = mailbox.take_latest() else {
        return;
    };
    #[cfg(feature = "metrics")]
    {
        metrics.record_present_submission_failure();
        commit_render_timings(
            timings,
            snapshot.frame_id,
            &mut snapshot.timings,
            &snapshot.latch_carry,
            SurfaceFrameOutcome::skipped(kui_frame::SlotOutcome::Occluded),
        );
    }
    #[cfg(not(feature = "metrics"))]
    let _ = (metrics, timings, &mut snapshot);
    recycle_spent(mailbox, snapshot);
}

fn render_loop_with_clock(
    mut presenter: impl PresentFrame,
    mailbox: &FrameMailbox,
    wake: &WakeSlot,
    clock: &impl FrameClock,
    metrics: &crate::metrics::MetricsCollector,
    timings: &RenderTimings,
) {
    // The lifetime guard is the final-report barrier: it is dropped only after
    // the mailbox has drained and every terminal submission outcome above has published
    // its latency tuple.
    let _active_render_thread = ActiveRenderThreadGuard::new(metrics);
    #[cfg(feature = "gpu-timing")]
    if let Some(sink) = timings.sink() {
        sink.set_gpu_timing_status(presenter.gpu_timing_status());
    }
    #[cfg(feature = "gpu-timing")]
    let mut gpu_frames: Vec<kui_frame::timings::GpuFrameTiming> = Vec::with_capacity(8);
    let mut readings = PresentedTimes::new();
    // Whether a frame has been presented: until one has, an occluded skip
    // asks the window task for a re-produce.
    let mut has_presented = false;
    // A new macOS window's first frame waits in the mailbox until the
    // system reports the window visible: wgpu refuses a drawable before
    // that. Read once; after the first wait the flag stays clear, so a later
    // frame pays one branch on this local.
    let mut held = !mailbox.is_shown();
    // V1-D12 (MR-05), A9: wait for a publication, apply its surface riders,
    // take the newest publication, check its composite, and acquire a
    // drawable only if the composite changes the screen; then take again.
    // The riders go first because a configure drops any held drawable:
    // applied after the acquire, they would waste it and block again with
    // the frame already chosen. Under Fifo the acquire blocks until the
    // swapchain frees a drawable. A publication that lands meanwhile
    // replaces the checked frame, so the frame presented is the newest
    // after the last acquire, not the one that woke this thread. A rider it
    // carries (a late rider) is applied by `check_and_acquire`, which
    // acquires again and selects again. wgpu-hal checks occlusion before
    // `nextDrawable`, so an occluded window never blocks here, and an idle
    // window or an identical composite never reaches the acquire at all.
    // Readings are read after each commit, never between the wake and the
    // present, and on the one timed wake `PresentedTimes` asks for.
    while readings.next_publication(mailbox, timings, wake, &mut presenter) {
        // Nothing is taken while a new window waits to be shown, so a newer
        // publication replaces this one and the newest is presented.
        if !wait_until_shown(&mut held, mailbox, &mut presenter, metrics, timings) {
            break;
        }
        #[cfg(feature = "metrics")]
        let render_thread_started_at = clock.now();
        presenter.apply_surface_riders(mailbox.take_surface_riders());
        // A9: take the newest publication before any acquire, check it,
        // and acquire only for a composite that changes the screen. Only
        // this thread takes from the mailbox, so the publication
        // `wait_for_publication` reported is still there. Stay correct
        // regardless: with nothing pending, nothing was acquired, so wait
        // again.
        let Some(snapshot) = select_newest(&mut presenter, mailbox, clock) else {
            continue;
        };
        let Checked {
            mut snapshot,
            check,
            check_cost,
            rider_left,
        } = check_and_acquire(&mut presenter, mailbox, clock, metrics, timings, snapshot);
        // The render stage. `r` is the check's own time plus the time from
        // here to the present call's return, in every build so that pacing
        // never depends on `metrics`. The acquire wait, which falls outside
        // the timed check and before here, is swapchain backpressure, not
        // render work. The renderer's budget r(T) runs from the same start
        // (PF-15). An identical composite is never rendered: it has no
        // render stage, and reads no clock for one.
        let render_started_at = (check == CompositeCheck::Changed).then(|| {
            let at = clock.now();
            snapshot.render_started_at = Some(at.checked_sub(check_cost).unwrap_or(at));
            at
        });
        // `Dequeued` stays this thread's wake for the slot (PF-4). On a
        // frame taken in place of the one it woke for
        // (`swapped_after_acquire`) the wake precedes the frame's own
        // `Published` stamp, so its `handoff_ns` reads 0, and
        // `render_cpu_ns` and the render-thread latency recorded below
        // start before it was published.
        #[cfg(feature = "metrics")]
        snapshot.timings.set_stamp(
            kui_frame::timings::FrameStage::Dequeued,
            render_thread_started_at,
        );
        let outcome = presenter.present_frame(&mut snapshot);

        match outcome.status() {
            SurfaceFrameStatus::Submitted => {
                // What the renderer deferred in this frame. Work that can
                // never fit r(T) is counted before the presented store
                // below, so a reader that saw the store sees the count.
                let deferrals = presenter.take_render_deferrals();
                if deferrals.never_fits() > 0 {
                    wake.note_deferral_suppressed();
                }
                has_presented = true;
                let present_returned_at = outcome.present_returned_at();
                // A rider still on the snapshot survived the late-rider
                // rounds: its check applied it, a configure. On a frame
                // taken after the acquire, that configure dropped the held
                // drawable and the composite acquired again. A configure
                // and swapchain backpressure are not render work, so this
                // frame's time is not a render cost (PF-3). A frame with no
                // render stage cannot submit: its present skips it.
                let render_cost = submitted_render_cost(
                    render_started_at.filter(|_| !rider_left),
                    check_cost,
                    &outcome,
                    clock,
                );
                // The frame's record keeps the same r the latch takes.
                #[cfg(feature = "metrics")]
                if let Some(cost) = render_cost {
                    snapshot.timings.render_cost_ns =
                        Some(u64::try_from(cost.render.as_nanos()).unwrap_or(u64::MAX));
                }
                // G-time: what this present's sentinel ring knew of the
                // GPU's time. A rider configure does not touch the GPU's
                // time, so it is noted on every submitted frame.
                wake.note_gpu_cost(outcome.gpu_cost());
                // The same poll's newest cost, with the frame it belongs to.
                if let Some(newest) = outcome.gpu_newest() {
                    wake.note_gpu_frame_cost(newest.frame_id, newest.cost);
                }
                // V1-D12, ADR-047 rule 4: store this frame's presented
                // feedback for the FrameScheduler on the window's WakeSlot.
                // The window task feeds it to the scheduler on its next
                // iteration; the store raises no wake. `exact: false`: the
                // instant is the present call's return, a lower bound on
                // when the frame is shown. The drawable's own reading
                // arrives frames later, as a separate exact event
                // (`WakeSlot::presented_exact`) that no decision reads yet.
                if let Some(at) = present_returned_at {
                    crate::metrics::startup::StartupTimeline::global()
                        .stamp_at(crate::metrics::startup::StartupStage::FirstPresent, at);
                    wake.presented(kui_frame::Presented {
                        frame_id: snapshot.frame_id,
                        at,
                        exact: false,
                        render_cost,
                    });
                }
                // ADR-047 rule 2: work that fits a later frame re-arms one.
                // Its region is in the compositor's damage already
                // (`damage_after_submit`); the window task requests Paint.
                // Signalled after the store, so the feedback is stored
                // before the wake the bit raises.
                if deferrals.fitting() > 0 {
                    wake.signal(WakeReason::DEFERRED);
                }
                #[cfg(feature = "metrics")]
                {
                    let (publish_latency, render_latency) = outcome
                        .present_submission_at()
                        .zip(snapshot.published_at)
                        .map_or((None, None), |(present_submission_at, published_at)| {
                            (
                                Some(present_submission_at.saturating_duration_since(published_at)),
                                Some(
                                    present_submission_at
                                        .saturating_duration_since(render_thread_started_at),
                                ),
                            )
                        });
                    metrics.record_present_submission(publish_latency, render_latency);
                }
            }
            SurfaceFrameStatus::Skipped(kui_frame::SlotOutcome::Occluded) if !has_presented => {
                #[cfg(feature = "metrics")]
                metrics.record_present_submission_failure();
                // wgpu refuses a drawable until the system reports the
                // window visible. The window task produces a new window's
                // first frame only once the host relayed that report, but
                // this acquire can still race it, and nothing else would
                // re-produce the frame. Until the first present, an occluded
                // skip therefore asks for a re-produce as a transient one
                // does; the window task retries it every refresh, or drops
                // it while it knows the window is covered.
                wake.signal(WakeReason::RETRY);
            }
            SurfaceFrameStatus::Skipped(outcome) if outcome.is_transient() => {
                #[cfg(feature = "metrics")]
                metrics.record_present_submission_failure();
                // H-3: every transient skip asks for a re-produce, and the
                // window task paces the repeats. The RETRY bit both wakes
                // the producer and tags the wake: the retry frame's tree is
                // clean by construction, so the producer's clean check must
                // not skip it (audits C4 + C6).
                wake.signal(WakeReason::RETRY);
            }
            SurfaceFrameStatus::Skipped(_) => {
                // `Occluded`: the un-occlude full-damage path recovers, and
                // the window task drops a retry it still owes.
                // `IdenticalComposite` (V1-D14, A9): nothing changed, so
                // nothing was acquired, rendered or presented, and no retry
                // is owed.
                // Either way the publication is terminal and counts with
                // the pre-present outcomes.
                #[cfg(feature = "metrics")]
                metrics.record_present_submission_failure();
            }
        }
        // The GPU costs this present read belong to earlier frames, whose
        // records are committed already: each lands on its own frame's,
        // under the lock that commits this one.
        #[cfg(feature = "metrics")]
        commit_render_timings(
            timings,
            snapshot.frame_id,
            &mut snapshot.timings,
            &snapshot.latch_carry,
            outcome,
        );
        readings.note(timings, wake, &snapshot, outcome, &presenter);
        readings.settle(timings, wake, &mut presenter);
        #[cfg(feature = "gpu-timing")]
        amend_gpu_timings(timings, &mut presenter, &mut gpu_frames);
        recycle_spent(mailbox, snapshot);
    }
    // Readings that arrived during the last frame.
    readings.settle(timings, wake, &mut presenter);
}

/// The render thread's side of the drawables' presented readings: the
/// presented frames waiting for theirs, and the display depth the joined
/// ones show. It runs in every build; only the record amend and the
/// counters need `metrics`.
///
/// A reading arrives one to three refreshes after its frame's present, on
/// whatever drain comes next: after each commit, or on the one timed wake
/// a burst's last frames take when their readings are not in. It joins
/// its frame by drawable id. Its time goes to the window's wake slot as
/// the frame's exact presented event, and into the display depth, which
/// the slot carries too. With `metrics`, the frame's committed record
/// trades its present-call lower bound for the reading (or is marked
/// `DrawableMissing`); until then a reader sees the lower bound.
///
/// The joined exact readings also drive the window's learned latch reserve
/// m ([`kui_frame::ReserveController`]), kept per (display, frame
/// latency). The controller takes a key at its first exact reading, so a
/// window with none (no Metal layer) keeps the scheduler's m; from then on
/// each such reading is one outcome, read against the depth of the last
/// drain, and a new m goes to the wake slot.
///
/// Cost per presented frame without `metrics`: one table write when the
/// frame is noted; then one drain of the layer's ring after each commit
/// (and on the timed wake), with, per reading, a host-clock conversion (a
/// resample at most once a second), a scan of the 16-entry table, a depth
/// sample, one store of the exact event and one reserve outcome (a handful
/// of compares and one entry write). Each drain also reads the display
/// generation and the frame latency, refreshes the depth estimate (32
/// buckets) and stores it, and stores m when it changed. No lock, no
/// allocation, and no clock read but the resample. An idle window takes at
/// most one timed wake per burst. `metrics` adds the record amend under the
/// frame-record mutex, the input-to-glass histograms under their mutex, the
/// counters, a load of the reserve's floor, a compare of the reserve's
/// report and, when what a reader sees changed (m, the floor, a key or a
/// count, which is every frame at the ceiling or in a depth stretch), a
/// copy of it under the hub's mutex.
struct PresentedTimes {
    join: kui_frame::PresentedJoin,
    depth: kui_frame::DisplayDepth,
    /// The present mode and display generation the depth belongs to.
    present_mode: Option<PresentMode>,
    display_generation: u64,
    /// The learned latch reserve; the key the window is on, and whether
    /// the controller follows it yet (from its first exact reading).
    reserve: kui_frame::ReserveController,
    key: kui_frame::ReserveKey,
    reserve_armed: bool,
    /// The depth estimate at the last drain, which the reserve reads.
    depth_estimate: Option<i64>,
    /// The m last stored on the wake slot.
    published_reserve: Option<Duration>,
    /// The reserve's report last copied to the window's hub.
    #[cfg(feature = "metrics")]
    reported: kui_frame::ReserveReport,
    /// The newest frame noted before the depth's last reset: its reading,
    /// and every older one, belongs to the previous display or mode.
    reset_at_frame: u64,
    newest_noted: u64,
    /// The newest frame whose exact presented event was stored.
    newest_exact: u64,
    /// The newest noted frame's native period, which paces the timed wake.
    wait_period_ns: u64,
    /// A frame was noted since the last timed wake.
    wake_owed: bool,
}

/// Refreshes the render thread waits, with frames still waiting for their
/// readings, before it reads them with no frame: a reading comes one to
/// three refreshes after its present.
const READING_WAIT_REFRESHES: u32 = 4;

/// The period the timed wake assumes for a frame with no native period.
const READING_WAIT_FALLBACK_PERIOD: Duration = Duration::from_nanos(16_666_667);

impl PresentedTimes {
    const fn new() -> Self {
        Self {
            join: kui_frame::PresentedJoin::new(),
            depth: kui_frame::DisplayDepth::new(),
            present_mode: None,
            display_generation: 0,
            reserve: kui_frame::ReserveController::new(),
            key: kui_frame::ReserveKey {
                display: 0,
                frame_latency: 0,
            },
            reserve_armed: false,
            depth_estimate: None,
            published_reserve: None,
            #[cfg(feature = "metrics")]
            reported: kui_frame::ReserveReport::EMPTY,
            reset_at_frame: 0,
            newest_noted: 0,
            newest_exact: 0,
            wait_period_ns: 0,
            wake_owed: false,
        }
    }

    /// How long the wait for the next publication may last: a few
    /// refreshes while a presented frame waits for its reading and no timed
    /// wake was taken since it was noted, else no limit. An idle window
    /// therefore takes at most one timed wake per burst.
    fn wait_timeout(&self) -> Option<Duration> {
        if !self.wake_owed || self.join.is_empty() {
            return None;
        }
        let period = if self.wait_period_ns > 0 {
            Duration::from_nanos(self.wait_period_ns)
        } else {
            READING_WAIT_FALLBACK_PERIOD
        };
        Some(period * READING_WAIT_REFRESHES)
    }

    /// Reset the depth when the present mode, the display or the frame
    /// latency changed: every frame noted so far belongs to the previous
    /// one. The reserve takes the new key at its first exact reading. A new
    /// present mode is noted on the window's hub (`metrics`), only when it
    /// changes.
    fn follow_display(
        &mut self,
        timings: &RenderTimings,
        wake: &WakeSlot,
        presenter: &impl PresentFrame,
    ) {
        let present_mode = presenter.present_mode();
        let display_generation = wake.display_generation();
        let frame_latency = presenter.frame_latency();
        if present_mode != self.present_mode
            || display_generation != self.display_generation
            || frame_latency != self.key.frame_latency
        {
            #[cfg(feature = "metrics")]
            if present_mode != self.present_mode
                && let Some(sink) = timings.sink()
            {
                sink.note_present_mode(present_mode);
            }
            #[cfg(not(feature = "metrics"))]
            let _ = timings;
            self.present_mode = present_mode;
            self.display_generation = display_generation;
            self.depth.reset();
            self.depth_estimate = None;
            self.reset_at_frame = self.newest_noted;
            self.key = kui_frame::ReserveKey {
                display: super::wake::display_of(display_generation),
                frame_latency,
            };
            self.reserve_armed = false;
        }
    }

    /// Wait for the next publication, `false` on shutdown. While a
    /// presented frame waits for its reading, the wait times out after a few
    /// refreshes, once per burst, and reads the readings then.
    fn next_publication(
        &mut self,
        mailbox: &FrameMailbox,
        timings: &RenderTimings,
        wake: &WakeSlot,
        presenter: &mut impl PresentFrame,
    ) -> bool {
        loop {
            match mailbox.wait_for_publication_within(self.wait_timeout()) {
                Publication::Pending => return true,
                Publication::Shutdown => return false,
                Publication::TimedOut => self.timed_wake(timings, wake, presenter),
            }
        }
    }

    /// The wait timed out: count the wake (`metrics`) and read the readings.
    fn timed_wake(
        &mut self,
        timings: &RenderTimings,
        wake: &WakeSlot,
        presenter: &mut impl PresentFrame,
    ) {
        self.wake_owed = false;
        #[cfg(feature = "metrics")]
        if let Some(sink) = timings.sink() {
            sink.note_presented_timed_wake();
            // A burst's last frames' GPU costs, read on the wake the
            // readings already take.
            let completed = presenter.collect_gpu_completions();
            // The newest pair reaches the app thread here, as a build
            // without `metrics` stores it at the next present's poll.
            if let Some(newest) = completed.as_slice().last() {
                wake.note_gpu_frame_cost(newest.frame_id, newest.cost);
            }
            let (gpu_costs, len) = gpu_cost_pairs(completed);
            let missed = sink.ring().amend_gpu_costs(&gpu_costs[..len]);
            sink.note_gpu_costs_lost(u64::from(completed.lost()), u64::from(missed));
        }
        self.settle(timings, wake, presenter);
    }

    /// Remember a presented frame's drawable, with the refresh it aimed at,
    /// its deadline and its present call's return. `presenter`'s present
    /// mode is the mode it was presented in: a change resets the depth
    /// before the frame counts toward it.
    fn note(
        &mut self,
        timings: &RenderTimings,
        wake: &WakeSlot,
        snapshot: &FrameSnapshot,
        outcome: SurfaceFrameOutcome,
        presenter: &impl PresentFrame,
    ) {
        use kui_frame::timings::stamp_ns;

        let Some(drawable_id) = outcome.drawable_id() else {
            return;
        };
        if outcome.status() != SurfaceFrameStatus::Submitted {
            return;
        }
        self.follow_display(timings, wake, presenter);
        self.newest_noted = snapshot.frame_id;
        let period_ns = u64::try_from(snapshot.native_period.as_nanos()).unwrap_or(u64::MAX);
        self.wait_period_ns = period_ns;
        self.wake_owed = true;
        let given_up = self.join.note(kui_frame::PendingPresent {
            frame_id: snapshot.frame_id,
            drawable_id,
            target_ns: snapshot.target.map_or(0, stamp_ns),
            period_ns,
            deadline_ns: snapshot.deadline.map_or(0, stamp_ns),
            present_returned_ns: outcome.present_returned_at().map_or(0, stamp_ns),
        });
        #[cfg(feature = "metrics")]
        if given_up.is_some()
            && let Some(sink) = timings.sink()
        {
            sink.note_presented_given_up();
        }
        #[cfg(not(feature = "metrics"))]
        let _ = (timings, given_up);
    }

    /// Join every reading that arrived to its frame, feed the exact ones to
    /// the learned reserve, and store the newest exact presented event, the
    /// window's display depth and a new m on `wake`.
    fn settle(
        &mut self,
        timings: &RenderTimings,
        wake: &WakeSlot,
        presenter: &mut impl PresentFrame,
    ) {
        self.follow_display(timings, wake, presenter);
        // TODO(F-80): frame-start lateness is measured only with `metrics`,
        // so a build without it keeps the unmeasured floor (1.5 ms); F-80
        // measures latch-started starts in every build and drops this cfg.
        #[cfg(feature = "metrics")]
        if let Some(floor) = wake.reserve_floor()
            && floor != self.reserve.floor()
        {
            self.reserve.set_floor(floor);
        }
        let Self {
            join,
            depth,
            reserve,
            key,
            reserve_armed,
            depth_estimate,
            reset_at_frame,
            newest_exact,
            ..
        } = self;
        let dropped = presenter.drain_presented(|reading| {
            if reading.discarded {
                // Dropped by the surface without a present: never noted.
                #[cfg(feature = "metrics")]
                if let Some(sink) = timings.sink() {
                    sink.note_presented_discarded();
                }
                return;
            }
            let Some(pending) = join.take(reading.drawable_id) else {
                // A presented drawable with no frame: given up, or a bug.
                #[cfg(feature = "metrics")]
                if let Some(sink) = timings.sink() {
                    sink.note_presented_unmatched();
                }
                return;
            };
            #[cfg(feature = "metrics")]
            amend_presented(timings, pending.frame_id, reading.at);
            let Some(at) = reading.at else {
                return;
            };
            if pending.frame_id > *newest_exact {
                *newest_exact = pending.frame_id;
                wake.presented_exact(kui_frame::Presented {
                    frame_id: pending.frame_id,
                    at,
                    exact: true,
                    render_cost: None,
                });
            }
            if pending.frame_id <= *reset_at_frame {
                return;
            }
            let presented_ns = kui_frame::timings::stamp_ns(at);
            if let Some(refreshes) = kui_frame::refreshes_after_target(
                presented_ns,
                pending.target_ns,
                pending.period_ns,
            ) {
                depth.sample(refreshes);
            }
            if !*reserve_armed && pending.period_ns > 0 {
                *reserve_armed = true;
                reserve.follow(*key, Duration::from_nanos(pending.period_ns), None);
            }
            if *reserve_armed {
                reserve.observe(
                    &kui_frame::PresentedOutcome {
                        presented_ns,
                        exact: true,
                        target_ns: pending.target_ns,
                        deadline_ns: pending.deadline_ns,
                        present_returned_ns: pending.present_returned_ns,
                        period_ns: pending.period_ns,
                    },
                    *depth_estimate,
                );
            }
        });
        let estimate = self.depth.estimate();
        self.depth_estimate = estimate;
        wake.note_display_depth(estimate);
        // The key's ceiling until its phase is learned, its m after.
        if let Some(m) = self
            .reserve
            .reserve_to_schedule()
            .filter(|_| self.reserve_armed)
            && self.published_reserve != Some(m)
        {
            self.published_reserve = Some(m);
            wake.note_latch_reserve(m);
        }
        #[cfg(feature = "metrics")]
        if let Some(sink) = timings.sink() {
            if dropped > 0 {
                sink.note_presented_dropped(dropped);
            }
            sink.note_display_depth(estimate);
            let report = self.reserve.report();
            if !report.reads_the_same(&self.reported) {
                self.reported = report;
                sink.note_latch_reserve(&report);
            }
        }
        #[cfg(not(feature = "metrics"))]
        let _ = (timings, dropped);
    }
}

/// Trade a frame's committed present-call lower bound for its drawable's
/// reading, or mark it `DrawableMissing`, and feed the input-to-glass
/// histograms from an exact one (`metrics`).
#[cfg(feature = "metrics")]
fn amend_presented(timings: &RenderTimings, frame_id: u64, at: Option<Instant>) {
    use kui_frame::timings::{DrawableReading, stamp_ns};

    let Some(sink) = timings.sink() else {
        return;
    };
    let reading = match at {
        Some(at) => DrawableReading::Presented(stamp_ns(at)),
        None => DrawableReading::Missing,
    };
    match sink.ring().amend_presented(frame_id, reading) {
        Some(record) => sink.note_presented_glass(&record),
        // The record left the amend search before its reading came.
        None => sink.note_presented_amend_missed(),
    }
}

/// Copy the render-stage stamps and terminal outcome onto the frame's
/// record, apply the V0 presented-time fallback (present-call lower bound),
/// count the frame's slot outcome, and commit the record to the window's
/// FrameTimings.
#[cfg(feature = "metrics")]
fn commit_render_timings(
    timings: &RenderTimings,
    frame_id: u64,
    record: &mut kui_frame::timings::FrameTimings,
    latch: &kui_frame::timings::LatchCarry,
    outcome: SurfaceFrameOutcome,
) {
    use kui_frame::SlotOutcome;
    use kui_frame::timings::{FrameOutcome, FrameStage};

    let Some(sink) = timings.sink() else {
        return;
    };
    record.frame_id = frame_id;
    let stamps = outcome.stamps();
    for (stage, at) in [
        (FrameStage::DamageDiffed, stamps.damage_diffed),
        (FrameStage::Acquired, stamps.acquired),
        (FrameStage::Encoded, stamps.encoded),
        (FrameStage::Submitted, stamps.submitted),
        (FrameStage::PresentCalled, stamps.present_called),
    ] {
        if let Some(at) = at {
            record.set_stamp(stage, at);
        }
    }
    record.outcome = match outcome.status() {
        SurfaceFrameStatus::Submitted => FrameOutcome::Submitted,
        SurfaceFrameStatus::Skipped(SlotOutcome::Occluded) => FrameOutcome::SkippedOccluded,
        SurfaceFrameStatus::Skipped(SlotOutcome::IdenticalComposite | SlotOutcome::NoDamage) => {
            FrameOutcome::SkippedEmptyDamage
        }
        SurfaceFrameStatus::Skipped(_) => FrameOutcome::SkippedTransient,
    };
    if record.outcome == FrameOutcome::Submitted {
        record.set_presented_lower_bound();
    }
    sink.note_slot_outcome(match outcome.status() {
        SurfaceFrameStatus::Submitted => SlotOutcome::Produced,
        SurfaceFrameStatus::Skipped(skipped) => skipped,
    });
    let completed = outcome.gpu_completions();
    let (gpu_costs, len) = gpu_cost_pairs(completed);
    let missed = sink.commit_frame_amending(*record, &gpu_costs[..len], latch);
    sink.note_gpu_costs_lost(u64::from(completed.lost()), u64::from(missed));
}

/// Each completed frame's (id, GPU cost in ns), at most one per sentinel
/// the ring holds (four), none off Metal: a fixed array and its length.
#[cfg(feature = "metrics")]
fn gpu_cost_pairs(
    completed: crate::graphics::GpuCompletions,
) -> ([(u64, u64); crate::graphics::GPU_IN_FLIGHT], usize) {
    let mut pairs = [(0, 0); crate::graphics::GPU_IN_FLIGHT];
    let done = completed.as_slice();
    for (pair, done) in pairs.iter_mut().zip(done) {
        *pair = (
            done.frame_id,
            u64::try_from(done.cost.as_nanos()).unwrap_or(u64::MAX),
        );
    }
    (pairs, done.len())
}

/// Commit a latest-wins-displaced frame as `Overwritten`, and return its
/// shell with clean timings, ready for recycling.
#[cfg(feature = "metrics")]
fn retire_displaced(timings: &RenderTimings, mut displaced: FrameSnapshot) -> FrameSnapshot {
    if let Some(sink) = timings.sink() {
        let mut record = displaced.timings;
        record.frame_id = displaced.frame_id;
        record.outcome = kui_frame::timings::FrameOutcome::Overwritten;
        let _ = sink.commit_frame_amending(record, &[], &displaced.latch_carry);
    }
    displaced.timings = kui_frame::timings::FrameTimings::default();
    displaced.latch_carry = kui_frame::timings::LatchCarry::default();
    displaced
}

/// Attach the presenter's finished GPU frame timings to their committed
/// FrameTimings records. They arrive a few frames after their submit.
#[cfg(feature = "gpu-timing")]
fn amend_gpu_timings(
    timings: &RenderTimings,
    presenter: &mut impl PresentFrame,
    scratch: &mut Vec<kui_frame::timings::GpuFrameTiming>,
) {
    presenter.drain_gpu_frame_timings(scratch);
    if let Some(sink) = timings.sink() {
        for gpu in scratch.iter() {
            sink.ring().amend_gpu(gpu.frame_id, *gpu);
        }
    }
    scratch.clear();
}

/// How many late-rider rounds the loop runs before it takes the newest
/// publication anyway (V1-D12).
///
/// A late rider is a present-mode or resize rider published during the
/// configure or the acquire. Before the acquire a round applies it and
/// takes again ([`select_newest`]). After it a round applies it, which
/// drops the held drawable, acquires again and selects again
/// ([`check_and_acquire`]); the publication it rode replaces the checked
/// frame, or a publication that lands during that re-acquire does, and
/// that one is presented. The bound keeps a stream of resizes, one per
/// slot, from holding the thread in configure and acquire with nothing
/// presented. Two rounds cover a rider during the acquire and another
/// during the re-acquire it forces.
const LATE_RIDER_ROUNDS: usize = 2;

/// What the loop presents after the check and the acquire (A9).
struct Checked {
    snapshot: FrameSnapshot,
    check: CompositeCheck,
    /// Time spent checking the snapshot presented: part of its render cost
    /// `r`. Zero after an `Identical` check, which is not timed.
    check_cost: Duration,
    /// A reconfiguring rider rode the snapshot into a check (PF-3).
    rider_left: bool,
}

impl Checked {
    /// Check `snapshot` and time the check.
    fn check(
        presenter: &mut impl PresentFrame,
        clock: &impl FrameClock,
        mut snapshot: FrameSnapshot,
        rider_left: bool,
    ) -> Self {
        let rider_left = rider_left || SurfaceRiders::ride(&snapshot);
        let started = clock.now();
        let check = presenter.check(&mut snapshot);
        // An identical composite is never rendered, so its check is no
        // frame's render cost and needs no second clock read.
        let check_cost = match check {
            CompositeCheck::Changed => clock.now().saturating_duration_since(started),
            CompositeCheck::Identical => Duration::ZERO,
        };
        Self {
            snapshot,
            check,
            check_cost,
            rider_left,
        }
    }
}

/// Take the newest publication before any acquire (A9).
///
/// A rider published since the loop applied the pending ones is applied
/// here, with no drawable held, and the take repeated, at most
/// [`LATE_RIDER_ROUNDS`] times; after that the newest is taken with its
/// rider on it, which the check applies. Riders are moved, never applied
/// twice. `None` when nothing is pending.
fn select_newest(
    presenter: &mut impl PresentFrame,
    mailbox: &FrameMailbox,
    #[cfg_attr(not(feature = "metrics"), allow(unused_variables))] clock: &impl FrameClock,
) -> Option<FrameSnapshot> {
    #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
    let mut taken = (0..LATE_RIDER_ROUNDS)
        .find_map(|_| match mailbox.take_latest_settled() {
            Ok(taken) => Some(taken),
            Err(riders) => {
                presenter.apply_surface_riders(riders);
                None
            }
        })
        .unwrap_or_else(|| mailbox.take_latest());
    #[cfg(feature = "metrics")]
    if let Some(snapshot) = taken.as_mut() {
        snapshot
            .timings
            .set_stamp(kui_frame::timings::FrameStage::TakeLatest, clock.now());
    }
    taken
}

/// Check `snapshot`, and acquire a drawable unless its composite is
/// identical; then take again, so the frame presented is the newest after
/// the last acquire (V1-D12, A9).
///
/// Every publication not presented keeps exactly one terminal outcome: one
/// displaced in the mailbox is retired `Overwritten` there, and one taken
/// and then replaced here is retired by [`replace`].
fn check_and_acquire(
    presenter: &mut impl PresentFrame,
    mailbox: &FrameMailbox,
    clock: &impl FrameClock,
    metrics: &crate::metrics::MetricsCollector,
    timings: &RenderTimings,
    snapshot: FrameSnapshot,
) -> Checked {
    let mut checked = Checked::check(presenter, clock, snapshot, false);
    if checked.check == CompositeCheck::Identical {
        // `design.md` §3's third skip level: no drawable for a composite
        // that changes nothing.
        return checked;
    }
    presenter.acquire();
    for _ in 0..LATE_RIDER_ROUNDS {
        match mailbox.take_latest_settled() {
            Ok(None) => return checked,
            Ok(Some(newer)) => {
                checked = replace(presenter, mailbox, clock, metrics, timings, checked, newer);
            }
            Err(riders) => {
                // The publication the riders came off stays pending, and
                // only this thread takes, so a later take in this call
                // returns it and `replace` checks it: the frame in hand is
                // not checked again. That check seeds the damage trackers
                // after the riders' full damage.
                presenter.apply_surface_riders(riders);
                presenter.acquire();
            }
        }
    }
    match mailbox.take_latest() {
        Some(newer) => replace(presenter, mailbox, clock, metrics, timings, checked, newer),
        None => checked,
    }
}

/// Retire `old`, a checked snapshot that `newer` replaced after the
/// acquire, and check `newer` (A9).
///
/// `old` keeps one terminal outcome: `Overwritten` in its record and
/// `Replaced` in the slot counts, and the present-submission collector
/// counts it with the pre-present outcomes. Its consumed input reaches the
/// screen with `newer`, as a mailbox overwrite's does. A frame that
/// replaces a changed one is changed too, because `old`'s damage stays in
/// the region.
#[cfg_attr(not(feature = "metrics"), allow(unused_variables, unused_mut))]
fn replace(
    presenter: &mut impl PresentFrame,
    mailbox: &FrameMailbox,
    clock: &impl FrameClock,
    metrics: &crate::metrics::MetricsCollector,
    timings: &RenderTimings,
    old: Checked,
    mut newer: FrameSnapshot,
) -> Checked {
    presenter.retire_checked(&old.snapshot);
    let spent = old.snapshot;
    #[cfg(feature = "metrics")]
    let spent = {
        newer
            .timings
            .set_stamp(kui_frame::timings::FrameStage::TakeLatest, clock.now());
        newer.timings.swapped_after_acquire = true;
        super::frame_mailbox::fold_displaced_input(&mut newer.timings, &spent.timings);
        metrics.record_present_submission_failure();
        if let Some(sink) = timings.sink() {
            sink.note_slot_outcome(kui_frame::SlotOutcome::Replaced);
        }
        retire_displaced(timings, spent)
    };
    recycle_spent(mailbox, spent);
    Checked::check(presenter, clock, newer, false)
}

/// Clean a spent snapshot's riders and publish stamp and hand its buffers
/// back to the producer (audit C7), so it refills them instead of
/// re-allocating the full primitive stream next frame. The riders were
/// applied to the surface, or are subsumed by skip recovery. Its timings
/// are already committed. The old elements drop on the producer thread at
/// `clear()` time, not here.
fn recycle_spent(mailbox: &FrameMailbox, mut snapshot: FrameSnapshot) {
    snapshot.pending_geometry = None;
    snapshot.present_mode = None;
    snapshot.force_full_damage = None;
    snapshot.background = None;
    #[cfg(feature = "metrics")]
    {
        snapshot.published_at = None;
        snapshot.timings = kui_frame::timings::FrameTimings::default();
    }
    mailbox.recycle_shell(snapshot);
}

/// Apply a publication's reconfiguring riders, in the V0 order.
///
/// The present mode, then the resize. Each drops a held drawable before
/// `configure` and forces full damage, so the frame carrying it is never
/// skipped as empty.
fn apply_riders(target: &mut impl FrameTarget, riders: SurfaceRiders) {
    if let Some(mode) = riders.present_mode {
        target.reconfigure_present_mode(mode, riders.viewport);
    }
    if let Some(pending) = riders.pending_geometry {
        let (physical_width, physical_height) = pending.geometry.physical_size();
        target.resize(
            physical_width,
            physical_height,
            pending.geometry.logical_size,
            pending.damage_reason,
        );
    }
}

/// Apply the riders still on a taken snapshot and its forced full damage,
/// then check its damage (A9).
///
/// On the normal path the loop moved the riders off before the take
/// ([`FrameMailbox::take_surface_riders`], [`select_newest`],
/// [`check_and_acquire`]), so none is left and a held drawable survives. A
/// rider still here arrived after [`LATE_RIDER_ROUNDS`] rounds, and only a
/// stream of riders reaches this: a resize or a present-mode change
/// published during each configure before the acquire, or during the
/// acquire and each re-acquire after it. Before the acquire no drawable is
/// held yet, and the loop acquires once after this check. After it,
/// applying the rider drops the held drawable and the render acquires
/// again once; a publication that lands during that re-acquire waits for
/// the next iteration. Either way the check holds a configure, so the loop
/// records no render cost for the frame (PF-3).
fn check_one_frame(target: &mut impl FrameTarget, snapshot: &mut FrameSnapshot) -> CompositeCheck {
    apply_riders(target, SurfaceRiders::take_from(snapshot));
    // `take_from` dropped forced full damage that a taken resize subsumes,
    // here or before the take, unless a background change rides it.
    if let Some(reason) = snapshot.force_full_damage {
        if let Some(background) = snapshot.background.take() {
            target.set_background(background);
        }
        target.mark_full_damage(snapshot.viewport, reason);
    }
    target.check_damage(snapshot)
}

/// Render a checked snapshot and run the post-present damage lifecycle
/// (clear on present, retain on skip); the loop drives skip recovery from
/// the status.
fn present_checked(
    target: &mut impl FrameTarget,
    snapshot: &mut FrameSnapshot,
) -> SurfaceFrameOutcome {
    let outcome = target.render_checked(snapshot);
    target.on_frame_submitted(outcome.status());
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::damage::FullDamageReason;
    use crate::event::WindowGeometry;
    use crate::render::PendingWindowGeometry;
    use kui_frame::SlotOutcome;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;
    use std::time::Instant;

    #[cfg(feature = "metrics")]
    struct ScriptedClock {
        instants: Mutex<VecDeque<Instant>>,
    }

    #[cfg(feature = "metrics")]
    impl ScriptedClock {
        fn new(instants: impl IntoIterator<Item = Instant>) -> Self {
            Self {
                instants: Mutex::new(instants.into_iter().collect()),
            }
        }
    }

    #[cfg(feature = "metrics")]
    impl FrameClock for ScriptedClock {
        fn now(&self) -> Instant {
            let mut instants = self.instants.lock().expect("scripted clock poisoned");
            if instants.len() > 1 {
                instants.pop_front().expect("non-empty")
            } else {
                *instants
                    .front()
                    .expect("scripted clock needs at least one instant")
            }
        }
    }

    /// A clock that moves only when a test advances it, so a test knows
    /// which presenter calls a measured span covered. The loop may read it
    /// any number of times: reading never moves it.
    struct SteppedClock {
        now: Mutex<Instant>,
    }

    impl SteppedClock {
        fn new() -> Self {
            Self {
                now: Mutex::new(Instant::now()),
            }
        }

        /// Move the clock forward by `by`, and return the new instant.
        fn advance(&self, by: Duration) -> Instant {
            let mut now = self.now.lock().expect("stepped clock poisoned");
            *now += by;
            *now
        }
    }

    impl FrameClock for SteppedClock {
        fn now(&self) -> Instant {
            *self.now.lock().expect("stepped clock poisoned")
        }
    }

    struct FixedPresenter(SurfaceFrameStatus);

    impl PresentFrame for FixedPresenter {
        fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            SurfaceFrameOutcome::for_test(self.0)
        }
    }

    #[cfg(feature = "metrics")]
    struct FixedOutcomePresenter(SurfaceFrameOutcome);

    #[cfg(feature = "metrics")]
    impl PresentFrame for FixedOutcomePresenter {
        fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.0
        }
    }

    #[cfg(feature = "metrics")]
    struct FinalizeAwarePresenter<'a> {
        clock: &'a ScriptedClock,
    }

    #[cfg(feature = "metrics")]
    impl PresentFrame for FinalizeAwarePresenter<'_> {
        fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            let present_returned_at = self.clock.now();
            let _finalize_finished_at = self.clock.now();
            SurfaceFrameOutcome::submitted_at(present_returned_at)
        }
    }

    /// Scripted presenter: pops one status per dequeued frame and reports
    /// each consumed `frame_id` back to the test thread, so the test can
    /// publish frames one at a time without latest-wins coalescing.
    struct ScriptedPresenter {
        script: std::vec::IntoIter<SurfaceFrameStatus>,
        consumed_tx: std_mpsc::Sender<u64>,
    }

    impl PresentFrame for ScriptedPresenter {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            let status = self.script.next().expect("present script exhausted");
            self.consumed_tx
                .send(snapshot.frame_id)
                .expect("test receiver alive");
            SurfaceFrameOutcome::for_test(status)
        }
    }

    /// Build a minimal snapshot tagged with `frame_id`.
    fn snapshot(frame_id: u64) -> FrameSnapshot {
        let mut snapshot = FrameSnapshot::from_recording(vec![], vec![], vec![], None);
        snapshot.frame_id = frame_id;
        snapshot
    }

    fn publish(mailbox: &FrameMailbox, snapshot: FrameSnapshot) -> Option<FrameSnapshot> {
        mailbox
            .publish(snapshot, crate::metrics::metrics())
            .expect("test mailbox is live")
    }

    /// Run `render_loop` against a scripted presenter, publishing one frame
    /// per script entry, and return how many `signal` calls carried
    /// `WakeReason::RETRY`.
    fn retries_for_script(script: Vec<SurfaceFrameStatus>) -> usize {
        use super::super::wake::WakeSlot;

        let mailbox = Arc::new(FrameMailbox::new());
        let wake = WakeSlot::new();
        let (consumed_tx, consumed_rx) = std_mpsc::channel();
        let frame_count = script.len() as u64;
        let presenter = ScriptedPresenter {
            script: script.into_iter(),
            consumed_tx,
        };
        let consumer = Arc::clone(&mailbox);
        let loop_wake = Arc::clone(&wake);
        let handle = std::thread::spawn(move || {
            render_loop(presenter, &consumer, &loop_wake, &RenderTimings::default());
        });
        for frame_id in 1..=frame_count {
            publish(&mailbox, snapshot(frame_id));
            let seen = consumed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("render loop must consume the published frame");
            assert_eq!(seen, frame_id, "frames must be consumed in order");
        }
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        wake.retry_signals()
    }

    #[test]
    fn transient_skip_requests_one_reproduce_ping() {
        // The skipped frame's content is otherwise lost: the mailbox is
        // empty, its demand was spent when it was produced, and no OS event
        // is coming. The loop must ask the producer for a frame.
        let pings = retries_for_script(vec![
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(pings, 1, "a transient skip must signal RETRY exactly once");
    }

    #[test]
    fn occluded_skip_does_not_request_a_reproduce() {
        // The OS will not present an invisible window; retrying is futile.
        // Recovery belongs to the un-occlude event (full-damage re-render).
        let pings = retries_for_script(vec![
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(pings, 0, "an occluded skip must not ping the producer");
    }

    /// wgpu refuses a drawable until the system reports the window visible,
    /// and a window's first acquire can race that report. Until the first
    /// present, an occluded skip asks for a re-produce, which the window
    /// task retries every refresh, or drops if it knows the window is
    /// covered. After it, an occluded skip asks for nothing.
    #[test]
    fn an_occluded_skip_requests_a_reproduce_only_before_the_first_present() {
        let pings = retries_for_script(vec![
            SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
            SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
        ]);
        assert_eq!(pings, 2, "each occluded skip before the first present");
    }

    #[test]
    fn every_transient_skip_requests_a_reproduce() {
        // H-3: a retry whose present fails again must ask again, or the
        // content stays stale on an idle scene. The window task paces the
        // repeats, so the render thread does not latch.
        let pings = retries_for_script(vec![
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(pings, 3, "each transient skip pings");
    }

    #[test]
    fn only_transient_skips_request_a_reproduce() {
        let pings = retries_for_script(vec![
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
            SurfaceFrameStatus::Skipped(SlotOutcome::IdenticalComposite),
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(pings, 2, "occlusion, empty damage and presents never ping");
    }

    #[test]
    fn each_surface_failure_requests_a_reproduce_and_no_other_skip_does() {
        // Before the first present an occluded skip asks too; no other
        // non-transient skip does, before it or after it.
        for (outcome, before_present, after_present) in [
            (SlotOutcome::SurfaceLost, 1, 1),
            (SlotOutcome::SurfaceOutdated, 1, 1),
            (SlotOutcome::AcquireTimeout, 1, 1),
            (SlotOutcome::Occluded, 1, 0),
            (SlotOutcome::IdenticalComposite, 0, 0),
        ] {
            assert_eq!(
                retries_for_script(vec![SurfaceFrameStatus::Skipped(outcome)]),
                before_present,
                "{outcome:?} before the first present"
            );
            assert_eq!(
                retries_for_script(vec![
                    SurfaceFrameStatus::Submitted,
                    SurfaceFrameStatus::Skipped(outcome)
                ]),
                after_present,
                "{outcome:?} after a present"
            );
        }
    }

    #[test]
    fn submitted_frames_never_ping() {
        let pings = retries_for_script(vec![
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(
            pings, 0,
            "returned present submissions must not ping the producer"
        );
    }

    /// Audits C4 + C6: the retry request is itself the tag. `RETRY` tells
    /// the producer that this clean-tree frame must still publish.
    #[test]
    fn a_transient_skip_signals_retry_and_nothing_else_does() {
        assert_eq!(
            retries_for_script(vec![SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost)]),
            1
        );
        assert_eq!(
            retries_for_script(vec![
                SurfaceFrameStatus::Submitted,
                SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
            ]),
            0,
            "present and occlusion must not tag a present retry"
        );
    }

    #[cfg(feature = "metrics")]
    fn latency_metrics_for(
        status: SurfaceFrameStatus,
        published_at: Instant,
        render_started_at: Instant,
        present_finished_at: Instant,
    ) -> crate::metrics::FrameMetrics {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let mut frame = snapshot(1);
        frame.published_at = Some(published_at);
        mailbox.publish(frame, &collector).expect("mailbox is live");
        mailbox.shutdown();

        let outcome = match status {
            SurfaceFrameStatus::Submitted => SurfaceFrameOutcome::submitted_at(present_finished_at),
            SurfaceFrameStatus::Skipped(reason) => SurfaceFrameOutcome::skipped(reason),
        };
        let clock = ScriptedClock::new([render_started_at]);
        render_loop_with_clock(
            FixedOutcomePresenter(outcome),
            &mailbox,
            &WakeSlot::new(),
            &clock,
            &collector,
            &RenderTimings::default(),
        );
        collector.collect()
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn returned_present_submission_records_publish_and_render_thread_latency() {
        let published_at = Instant::now();
        let metrics = latency_metrics_for(
            SurfaceFrameStatus::Submitted,
            published_at,
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(10),
        );

        assert_eq!(metrics.publish_to_present_submission_sample_count, 1);
        assert_eq!(metrics.published_frame_count, 1);
        assert_eq!(metrics.present_submission_count, 1);
        assert_eq!(metrics.present_submission_failure_count, 0);
        assert_eq!(metrics.inflight_frame_count, 0);
        assert_eq!(
            metrics.publish_to_present_submission_total_time,
            Duration::from_millis(10)
        );
        assert_eq!(
            metrics.publish_to_present_submission_max_time,
            Duration::from_millis(10)
        );
        assert_eq!(
            metrics.render_thread_present_submission_total_time,
            Duration::from_millis(4)
        );
        assert_eq!(
            metrics.render_thread_present_submission_max_time,
            Duration::from_millis(4)
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn present_submission_timestamp_excludes_presenter_finalize_work() {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let published_at = Instant::now();
        let mut frame = snapshot(1);
        frame.published_at = Some(published_at);
        mailbox.publish(frame, &collector).expect("mailbox is live");
        mailbox.shutdown();

        // The loop reads the wake, the take, the check's start and end and
        // the render stage's start; the presenter then reads the present
        // call's return and the end of its finalisation.
        let clock = ScriptedClock::new([
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(10),
            published_at + Duration::from_millis(25),
        ]);
        render_loop_with_clock(
            FinalizeAwarePresenter { clock: &clock },
            &mailbox,
            &WakeSlot::new(),
            &clock,
            &collector,
            &RenderTimings::default(),
        );

        let metrics = collector.collect();
        assert_eq!(
            metrics.publish_to_present_submission_total_time,
            Duration::from_millis(10),
            "present-submission latency must stop when Queue::present returns"
        );
        assert_eq!(
            metrics.render_thread_present_submission_total_time,
            Duration::from_millis(4),
            "renderer finalization and damage bookkeeping are outside the boundary"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn surface_skip_records_failed_terminal_outcome_without_latency() {
        for status in [
            SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost),
            SurfaceFrameStatus::Skipped(SlotOutcome::Occluded),
            SurfaceFrameStatus::Skipped(SlotOutcome::IdenticalComposite),
        ] {
            let published_at = Instant::now();
            let metrics = latency_metrics_for(
                status,
                published_at,
                published_at + Duration::from_millis(6),
                published_at + Duration::from_millis(10),
            );
            assert_eq!(metrics.publish_to_present_submission_sample_count, 0);
            assert_eq!(metrics.published_frame_count, 1);
            assert_eq!(metrics.present_submission_count, 0);
            assert_eq!(metrics.present_submission_failure_count, 1);
            assert_eq!(metrics.inflight_frame_count, 0);
            assert_eq!(
                metrics.publish_to_present_submission_total_time,
                Duration::ZERO
            );
            assert_eq!(
                metrics.publish_to_present_submission_max_time,
                Duration::ZERO
            );
            assert_eq!(
                metrics.render_thread_present_submission_total_time,
                Duration::ZERO
            );
            assert_eq!(
                metrics.render_thread_present_submission_max_time,
                Duration::ZERO
            );
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn overwritten_frame_never_contributes_to_present_submission() {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let base = Instant::now();
        let mut older = snapshot(1);
        older.published_at = Some(base);
        let mut newer = snapshot(2);
        newer.published_at = Some(base + Duration::from_millis(8));
        mailbox.publish(older, &collector).expect("mailbox is live");
        let displaced = mailbox
            .publish(newer, &collector)
            .expect("mailbox is live")
            .expect("older frame overwritten");
        assert!(displaced.published_at.is_none());
        mailbox.shutdown();

        let clock = ScriptedClock::new([base + Duration::from_millis(9)]);
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::submitted_at(
                base + Duration::from_millis(12),
            )),
            &mailbox,
            &WakeSlot::new(),
            &clock,
            &collector,
            &RenderTimings::default(),
        );

        let metrics = collector.collect();
        assert_eq!(metrics.publish_to_present_submission_sample_count, 1);
        assert_eq!(metrics.published_frame_count, 2);
        assert_eq!(metrics.mailbox_overwrite_count, 1);
        assert_eq!(metrics.present_submission_count, 1);
        assert_eq!(metrics.inflight_frame_count, 0);
        assert_eq!(
            metrics.publish_to_present_submission_total_time,
            Duration::from_millis(4),
            "latency must start at the surviving frame's publish, not the overwritten frame's"
        );
        assert_eq!(
            metrics.render_thread_present_submission_total_time,
            Duration::from_millis(3)
        );
        assert!(
            mailbox
                .take_shell()
                .expect("presented shell recycled")
                .published_at
                .is_none(),
            "presented shells must be timestamp-clean before reuse"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn render_loop_lifetime_metric_reaches_zero_only_after_loop_exit() {
        let mailbox = Arc::new(FrameMailbox::new());
        let collector = Arc::new(crate::metrics::MetricsCollector::new());
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_collector = Arc::clone(&collector);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                FixedPresenter(SurfaceFrameStatus::Submitted),
                &loop_mailbox,
                &WakeSlot::new(),
                &SystemFrameClock,
                &loop_collector,
                &RenderTimings::default(),
            );
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while collector
            .collect_present_submission_metrics()
            .active_render_threads
            == 0
        {
            assert!(
                Instant::now() < deadline,
                "render loop did not publish its active lifetime"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            collector
                .collect_present_submission_metrics()
                .active_render_threads,
            1
        );

        mailbox.shutdown();
        handle.join().expect("render loop exits after shutdown");
        assert_eq!(
            collector
                .collect_present_submission_metrics()
                .active_render_threads,
            0,
            "zero is published only by the render-loop lifetime guard's drop"
        );
    }

    #[cfg(feature = "metrics")]
    fn observed_timings() -> Arc<crate::metrics::WindowTimings> {
        Arc::new(crate::metrics::WindowTimings::new(
            crate::window::WindowSessionId::next(),
            Duration::from_micros(8_333),
            16,
        ))
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_submitted_frame_commits_every_render_stage_and_its_input_latency() {
        use crate::graphics::RenderStageStamps;
        use crate::metrics::InputSpan;
        use kui_frame::timings::{
            FrameOutcome, FrameStage, FrameTimings, PresentedSource, stamp_ns, timing_epoch,
        };

        let input_at = timing_epoch() + Duration::from_millis(100);
        let published_at = input_at + Duration::from_micros(1_200);
        let dequeued_at = published_at + Duration::from_micros(200);
        let diffed_at = dequeued_at + Duration::from_micros(100);
        let acquired_at = diffed_at + Duration::from_micros(50);
        let encoded_at = acquired_at + Duration::from_micros(600);
        let submitted_at = encoded_at + Duration::from_micros(40);
        let present_called_at = submitted_at + Duration::from_micros(30);

        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let mut frame = snapshot(1);
        frame.published_at = Some(published_at);
        frame.timings = FrameTimings::new(1);
        frame.timings.set_stamp(FrameStage::Published, published_at);
        let mut input = InputSpan::default();
        input.note(input_at, input_at + Duration::from_micros(300));
        input.apply_to(&mut frame.timings);
        mailbox.publish(frame, &collector).expect("mailbox is live");
        mailbox.shutdown();

        let stamps = RenderStageStamps {
            damage_diffed: Some(diffed_at),
            acquired: Some(acquired_at),
            encoded: Some(encoded_at),
            submitted: Some(submitted_at),
            present_called: Some(present_called_at),
        };
        let timings = observed_timings();
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::from_parts_for_test(
                SurfaceFrameStatus::Submitted,
                stamps,
            )),
            &mailbox,
            &WakeSlot::new(),
            &ScriptedClock::new([dequeued_at]),
            &collector,
            &RenderTimings::observing(Arc::clone(&timings)),
        );

        let mut records = Vec::new();
        let read = timings.ring().read_since(0, 0, &mut records);
        assert_eq!(read.next_cursor, 1);
        let record = records[0];
        assert_eq!(record.frame_id, 1);
        assert_eq!(record.outcome, FrameOutcome::Submitted);
        for (stage, at) in [
            (FrameStage::Published, published_at),
            (FrameStage::Dequeued, dequeued_at),
            (FrameStage::DamageDiffed, diffed_at),
            (FrameStage::Acquired, acquired_at),
            (FrameStage::Encoded, encoded_at),
            (FrameStage::Submitted, submitted_at),
            (FrameStage::PresentCalled, present_called_at),
        ] {
            assert_eq!(record.stamp(stage), Some(stamp_ns(at)), "{stage:?}");
        }
        assert_eq!(
            record.presented_source,
            PresentedSource::PresentCallLowerBound
        );
        assert_eq!(record.presented_ns, stamp_ns(present_called_at));
        let latency = record
            .input_to_present_call()
            .expect("the frame consumed input");
        assert_eq!(
            latency.newest_ns,
            stamp_ns(present_called_at) - stamp_ns(input_at)
        );
        assert_eq!(
            timings
                .input_latency()
                .to_present_call_newest
                .sample_count(),
            1
        );
        assert_eq!(
            timings
                .link_slot_counters(present_called_at)
                .frames_presented,
            1
        );
    }

    /// Run one frame through the render loop with `outcome`, and return its
    /// committed record and the window's timings.
    #[cfg(feature = "metrics")]
    fn commit_one_frame(
        frame_id: u64,
        dequeued_at: Instant,
        outcome: SurfaceFrameOutcome,
    ) -> (
        kui_frame::timings::FrameTimings,
        Arc<crate::metrics::WindowTimings>,
    ) {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        mailbox
            .publish(snapshot(frame_id), &collector)
            .expect("mailbox is live");
        mailbox.shutdown();
        let timings = observed_timings();
        render_loop_with_clock(
            FixedOutcomePresenter(outcome),
            &mailbox,
            &WakeSlot::new(),
            &ScriptedClock::new([dequeued_at]),
            &collector,
            &RenderTimings::observing(Arc::clone(&timings)),
        );
        assert_eq!(timings.ring().total_committed(), 1);
        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        (records[0], timings)
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_skipped_frame_commits_its_outcome_without_a_presented_time() {
        use kui_frame::timings::{
            FrameOutcome, FrameStage, PresentedSource, stamp_ns, timing_epoch,
        };

        let dequeued_at = timing_epoch() + Duration::from_secs(3);
        let (record, timings) = commit_one_frame(
            2,
            dequeued_at,
            SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost),
        );
        assert_eq!(record.frame_id, 2);
        assert_eq!(record.outcome, FrameOutcome::SkippedTransient);
        assert_eq!(
            record.stamp(FrameStage::Dequeued),
            Some(stamp_ns(dequeued_at))
        );
        assert_eq!(record.presented_source, PresentedSource::None);
        assert_eq!(timings.link_slot_counters(dequeued_at).frames_presented, 0);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn an_occluded_frame_commits_skipped_occluded_without_a_presented_time() {
        use crate::graphics::RenderStageStamps;
        use kui_frame::timings::{
            FrameOutcome, FrameStage, PresentedSource, stamp_ns, timing_epoch,
        };

        let dequeued_at = timing_epoch() + Duration::from_secs(5);
        let diffed_at = dequeued_at + Duration::from_micros(80);
        let mut stamps = RenderStageStamps::new();
        stamps.damage_diffed = Some(diffed_at);
        let (record, timings) = commit_one_frame(
            6,
            dequeued_at,
            SurfaceFrameOutcome::skipped_with(SlotOutcome::Occluded, stamps),
        );
        assert_eq!(record.frame_id, 6);
        assert_eq!(record.outcome, FrameOutcome::SkippedOccluded);
        assert_eq!(
            record.stamp(FrameStage::Dequeued),
            Some(stamp_ns(dequeued_at))
        );
        assert_eq!(
            record.stamp(FrameStage::DamageDiffed),
            Some(stamp_ns(diffed_at)),
            "stages reached before the skip are kept"
        );
        assert_eq!(record.stamp(FrameStage::PresentCalled), None);
        assert_eq!(record.presented_source, PresentedSource::None);
        assert_eq!(record.presented_ns, 0);
        assert_eq!(timings.link_slot_counters(dequeued_at).frames_presented, 0);
    }

    /// The per-frame record keeps its variants: each skip outcome a surface
    /// reports records as the `FrameOutcome` it always did, and counts once
    /// in the slot counts as itself.
    #[test]
    #[cfg(feature = "metrics")]
    fn each_skip_outcome_commits_the_frame_outcome_it_maps_to() {
        use kui_frame::timings::{FrameOutcome, timing_epoch};

        let dequeued_at = timing_epoch() + Duration::from_secs(9);
        for (outcome, recorded) in [
            (SlotOutcome::SurfaceLost, FrameOutcome::SkippedTransient),
            (SlotOutcome::SurfaceOutdated, FrameOutcome::SkippedTransient),
            (SlotOutcome::AcquireTimeout, FrameOutcome::SkippedTransient),
            (SlotOutcome::Occluded, FrameOutcome::SkippedOccluded),
            (
                SlotOutcome::IdenticalComposite,
                FrameOutcome::SkippedEmptyDamage,
            ),
            (SlotOutcome::NoDamage, FrameOutcome::SkippedEmptyDamage),
        ] {
            let (record, timings) =
                commit_one_frame(3, dequeued_at, SurfaceFrameOutcome::skipped(outcome));
            assert_eq!(record.outcome, recorded, "{outcome:?}");
            let counts = timings.slot_outcomes(dequeued_at);
            // `SkippedMissed` is the link-slot accountant's, not a commit's.
            for counted in SlotOutcome::ALL
                .into_iter()
                .filter(|counted| *counted != SlotOutcome::SkippedMissed)
            {
                assert_eq!(
                    counts.get(counted),
                    u64::from(counted == outcome),
                    "a {outcome:?} skip counted as {counted:?}"
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn an_overwritten_frame_is_committed_before_its_shell_is_recycled() {
        use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, stamp_ns, timing_epoch};

        let timings = observed_timings();
        let produce_start = timing_epoch() + Duration::from_secs(4);
        let mut displaced = snapshot(3);
        displaced
            .timings
            .set_stamp(FrameStage::ProduceStart, produce_start);
        let shell = retire_displaced(&RenderTimings::observing(Arc::clone(&timings)), displaced);
        assert_eq!(shell.timings, FrameTimings::default());

        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        assert_eq!(records[0].frame_id, 3);
        assert_eq!(records[0].outcome, FrameOutcome::Overwritten);
        assert_eq!(
            records[0].stamp(FrameStage::ProduceStart),
            Some(stamp_ns(produce_start)),
            "the UI stamps the displaced frame reached survive into its record"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn displaced_input_is_measured_once_on_the_frame_that_shows_it() {
        use crate::graphics::RenderStageStamps;
        use crate::metrics::InputSpan;
        use kui_frame::timings::{FrameOutcome, FrameTimings, stamp_ns, timing_epoch};

        let input_at = timing_epoch() + Duration::from_millis(200);
        let dequeued_at = input_at + Duration::from_millis(10);
        let present_called_at = input_at + Duration::from_millis(20);
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let timings = observed_timings();
        let render_timings = RenderTimings::observing(Arc::clone(&timings));

        // Frame 1 consumed input; frame 2 (no input) displaces it, as
        // `RenderThread::publish` does.
        let mut older = snapshot(1);
        older.timings = FrameTimings::new(1);
        let mut input = InputSpan::default();
        input.note(input_at, input_at + Duration::from_micros(300));
        input.apply_to(&mut older.timings);
        mailbox.publish(older, &collector).expect("mailbox is live");
        let shell = mailbox
            .publish(snapshot(2), &collector)
            .expect("mailbox is live")
            .expect("frame 1 displaced");
        mailbox.recycle_shell(retire_displaced(&render_timings, shell));
        mailbox.shutdown();

        let mut stamps = RenderStageStamps::new();
        stamps.present_called = Some(present_called_at);
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::from_parts_for_test(
                SurfaceFrameStatus::Submitted,
                stamps,
            )),
            &mailbox,
            &WakeSlot::new(),
            &ScriptedClock::new([dequeued_at]),
            &collector,
            &render_timings,
        );

        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.frame_id, record.outcome))
                .collect::<Vec<_>>(),
            [(1, FrameOutcome::Overwritten), (2, FrameOutcome::Submitted)]
        );
        assert_eq!(
            records[0].input_count, 1,
            "the Overwritten record keeps its own input"
        );
        assert_eq!(
            records[1]
                .input_to_present_call()
                .map(|latency| latency.oldest_ns),
            Some(stamp_ns(present_called_at) - stamp_ns(input_at)),
            "the frame that shows the input measures it"
        );
        let histograms = timings.input_latency();
        assert_eq!(
            histograms.frames_with_input, 1,
            "the input is measured once, on the Submitted frame"
        );
        assert_eq!(histograms.to_present_call_oldest.sample_count(), 1);
    }

    /// Presenter that reports each dequeued frame, then blocks until the
    /// test releases it, so the test can act while a present is in flight.
    #[cfg(feature = "metrics")]
    struct GatedPresenter {
        dequeued_tx: std_mpsc::Sender<u64>,
        release_rx: std_mpsc::Receiver<()>,
    }

    #[cfg(feature = "metrics")]
    impl PresentFrame for GatedPresenter {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.dequeued_tx
                .send(snapshot.frame_id)
                .expect("test receiver alive");
            self.release_rx
                .recv()
                .expect("the test releases every present");
            SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_frame_pending_at_shutdown_is_drained_and_committed() {
        use kui_frame::timings::FrameOutcome;

        let mailbox = Arc::new(FrameMailbox::new());
        let collector = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        let (dequeued_tx, dequeued_rx) = std_mpsc::channel();
        let (release_tx, release_rx) = std_mpsc::channel();
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_collector = Arc::clone(&collector);
        let loop_timings = RenderTimings::observing(Arc::clone(&timings));
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                GatedPresenter {
                    dequeued_tx,
                    release_rx,
                },
                &loop_mailbox,
                &WakeSlot::new(),
                &SystemFrameClock,
                &loop_collector,
                &loop_timings,
            );
        });

        mailbox
            .publish(snapshot(1), &collector)
            .expect("mailbox is live");
        assert_eq!(
            dequeued_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("frame 1 dequeued"),
            1
        );
        // Frame 1 is mid-present. Frame 2 lands in the slot, and the window
        // shuts down before the render thread comes back for it.
        mailbox
            .publish(snapshot(2), &collector)
            .expect("mailbox is live");
        mailbox.shutdown();
        release_tx.send(()).expect("render loop alive");
        assert_eq!(
            dequeued_rx.recv_timeout(Duration::from_secs(5)).expect(
                "wait_for_publication reports the pending frame before it checks for shutdown"
            ),
            2
        );
        release_tx.send(()).expect("render loop alive");
        handle.join().expect("render loop exits after draining");

        let mut records = Vec::new();
        let read = timings.ring().read_since(0, 0, &mut records);
        assert_eq!(read.dropped, 0);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.frame_id, record.outcome))
                .collect::<Vec<_>>(),
            [(1, FrameOutcome::Submitted), (2, FrameOutcome::Submitted)],
            "the frame pending at shutdown is committed, not lost"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn frames_without_a_timings_sink_still_recycle_clean_shells() {
        use kui_frame::timings::{FrameStage, FrameTimings};

        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let mut frame = snapshot(4);
        frame
            .timings
            .set_stamp(FrameStage::ProduceStart, Instant::now());
        mailbox.publish(frame, &collector).expect("mailbox is live");
        mailbox.shutdown();
        render_loop_with_clock(
            FixedPresenter(SurfaceFrameStatus::Submitted),
            &mailbox,
            &WakeSlot::new(),
            &ScriptedClock::new([Instant::now()]),
            &collector,
            &RenderTimings::default(),
        );
        let shell = mailbox.take_shell().expect("consumed shell recycled");
        assert_eq!(shell.timings, FrameTimings::default());
    }

    #[cfg(feature = "gpu-timing")]
    struct GpuReportingPresenter {
        pending: Vec<kui_frame::timings::GpuFrameTiming>,
    }

    #[cfg(feature = "gpu-timing")]
    impl PresentFrame for GpuReportingPresenter {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.pending.push(kui_frame::timings::GpuFrameTiming {
                frame_id: snapshot.frame_id,
                pass_count: 2,
                degenerate_pass_count: 0,
                busy_ns: 900_000,
                span_ns: 1_100_000,
            });
            SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
        }

        fn drain_gpu_frame_timings(&mut self, out: &mut Vec<kui_frame::timings::GpuFrameTiming>) {
            out.append(&mut self.pending);
        }

        fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
            crate::metrics::GpuTimingStatus::Active
        }
    }

    #[test]
    #[cfg(feature = "gpu-timing")]
    fn gpu_frame_timings_amend_the_committed_record() {
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        mailbox
            .publish(snapshot(5), &collector)
            .expect("mailbox is live");
        mailbox.shutdown();
        let timings = observed_timings();
        render_loop_with_clock(
            GpuReportingPresenter {
                pending: Vec::new(),
            },
            &mailbox,
            &WakeSlot::new(),
            &ScriptedClock::new([Instant::now()]),
            &collector,
            &RenderTimings::observing(Arc::clone(&timings)),
        );
        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        assert_eq!(records[0].frame_id, 5);
        assert_eq!(records[0].gpu.map(|gpu| gpu.busy_ns), Some(900_000));
        assert_eq!(
            timings.gpu_timing_status(),
            crate::metrics::GpuTimingStatus::Active
        );
    }

    /// Presents frames 1 to 5 on a stepped clock, each rendering for its
    /// own time, and reports each frame's GPU cost with the present of the
    /// frame two after it, as a sentinel ring a frame behind the GPU does.
    /// The next frame is published from inside each present.
    #[cfg(feature = "metrics")]
    struct LaggedGpuPresenter<'a> {
        clock: &'a SteppedClock,
        mailbox: &'a FrameMailbox,
        metrics: &'a crate::metrics::MetricsCollector,
        last: u64,
    }

    #[cfg(feature = "metrics")]
    impl LaggedGpuPresenter<'_> {
        /// Frame `n`'s UI cost (`ProduceStart` to `Published`), render cost
        /// and GPU cost: distinct per frame and per stage.
        fn costs(n: u64) -> (Duration, Duration, Duration) {
            (
                Duration::from_micros(1_000 + n),
                Duration::from_micros(2_000 + n),
                Duration::from_micros(3_000 + n),
            )
        }

        fn frame(&self, n: u64) -> FrameSnapshot {
            use kui_frame::timings::{FrameStage, FrameTimings};

            let mut frame = snapshot(n);
            let published_at = self.clock.now();
            frame.timings = FrameTimings::new(n);
            frame
                .timings
                .set_stamp(FrameStage::ProduceStart, published_at - Self::costs(n).0);
            frame.timings.set_stamp(FrameStage::Published, published_at);
            frame
        }
    }

    #[cfg(feature = "metrics")]
    impl PresentFrame for LaggedGpuPresenter<'_> {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            use crate::graphics::{FrameGpuCost, GpuCompletions};

            let n = snapshot.frame_id;
            let present_returned_at = self.clock.advance(Self::costs(n).1);
            let mut completed = GpuCompletions::EMPTY;
            if n > 2 {
                completed.push(FrameGpuCost {
                    frame_id: n - 2,
                    cost: Self::costs(n - 2).2,
                });
            }
            if n == self.last {
                self.mailbox.shutdown();
            } else {
                self.mailbox
                    .publish(self.frame(n + 1), self.metrics)
                    .expect("mailbox is live");
            }
            SurfaceFrameOutcome::submitted_at(present_returned_at).with_gpu_completions(completed)
        }
    }

    /// A frame's GPU cost arrives frames after it was presented, and lands
    /// on that frame's own record: after frame 5, each of frames 1 to 3
    /// holds its own UI, render and GPU cost, and frames 4 and 5, whose GPU
    /// costs have not arrived, hold none yet.
    #[test]
    #[cfg(feature = "metrics")]
    fn each_record_holds_its_own_frames_ui_render_and_gpu_costs() {
        const LAST: u64 = 5;
        // Every UI stamp falls after the timing epoch.
        let _ = kui_frame::timings::timing_epoch();
        let clock = SteppedClock::new();
        clock.advance(Duration::from_secs(1));
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let timings = observed_timings();
        let presenter = LaggedGpuPresenter {
            clock: &clock,
            mailbox: &mailbox,
            metrics: &collector,
            last: LAST,
        };
        mailbox
            .publish(presenter.frame(1), &collector)
            .expect("mailbox is live");
        render_loop_with_clock(
            presenter,
            &mailbox,
            &WakeSlot::new(),
            &clock,
            &collector,
            &RenderTimings::observing(Arc::clone(&timings)),
        );
        assert_eq!(
            timings.ring().locks(),
            LAST,
            "one ring lock per present commits its record and the GPU costs its poll read"
        );
        let mut records = Vec::new();
        timings.ring().latest(LAST as usize, &mut records);
        /// A record's frame and its u, r and g, in ns.
        type Costs = (u64, Option<u64>, Option<u64>, Option<u64>);
        let nanos = |d: Duration| u64::try_from(d.as_nanos()).expect("fits");
        let held: Vec<Costs> = records
            .iter()
            .map(|r| (r.frame_id, r.ui_ns(), r.render_cost_ns, r.gpu_cost_ns))
            .collect();
        let expected: Vec<Costs> = (1..=LAST)
            .map(|n| {
                let (u, r, g) = LaggedGpuPresenter::costs(n);
                (
                    n,
                    Some(nanos(u)),
                    Some(nanos(r)),
                    (n + 2 <= LAST).then(|| nanos(g)),
                )
            })
            .collect();
        assert_eq!(held, expected, "(frame, u, r, g) per record");
    }

    /// The frame's render cost rides on its presented feedback, with
    /// the present call the window task subtracts from its GPU time.
    #[test]
    fn a_submitted_frame_reports_its_render_cost_with_its_feedback() {
        use super::super::wake::WakeSlot;

        struct PresentCallPresenter;

        impl PresentFrame for PresentCallPresenter {
            fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
                SurfaceFrameOutcome::submitted_at(Instant::now())
                    .with_present_call(Duration::from_micros(250))
            }
        }

        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(1));
        mailbox.shutdown();
        let wake = WakeSlot::new();
        render_loop(
            PresentCallPresenter,
            &mailbox,
            &wake,
            &RenderTimings::default(),
        );
        let presented = wake.take_presented().expect("the frame's feedback");
        let cost = presented
            .render_cost
            .expect("take→present return is measured in every build");
        assert_eq!(
            (presented.frame_id, cost.present_call),
            (1, Duration::from_micros(250))
        );
    }

    #[test]
    fn a_submitted_frame_passes_its_gpu_cost_to_the_window() {
        use super::super::wake::WakeSlot;
        use crate::graphics::GpuCostSample;

        struct GpuCostPresenter(GpuCostSample);

        impl PresentFrame for GpuCostPresenter {
            fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
                SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted).with_gpu_cost(self.0)
            }
        }

        for sample in [
            GpuCostSample::Fresh(Duration::from_micros(900)),
            GpuCostSample::Stale,
            GpuCostSample::Unmeasured,
        ] {
            let mailbox = FrameMailbox::new();
            publish(&mailbox, snapshot(1));
            mailbox.shutdown();
            let wake = WakeSlot::new();
            wake.note_gpu_cost(GpuCostSample::Fresh(Duration::from_millis(7)));
            render_loop(
                GpuCostPresenter(sample),
                &mailbox,
                &wake,
                &RenderTimings::default(),
            );
            assert_eq!(
                wake.gpu_cost(),
                sample,
                "the present's report replaces the last one"
            );
        }
    }

    /// The newest frame-tagged GPU cost a present's poll read reaches the
    /// wake slot with its frame id, in every build.
    #[test]
    fn a_submitted_frame_stores_the_newest_tagged_gpu_cost() {
        use super::super::wake::WakeSlot;
        use crate::graphics::FrameGpuCost;

        struct TaggedPresenter;

        impl PresentFrame for TaggedPresenter {
            fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
                let newest = FrameGpuCost {
                    frame_id: 7,
                    cost: Duration::from_micros(2_500),
                };
                let outcome = SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted);
                #[cfg(not(feature = "metrics"))]
                let outcome = outcome.with_gpu_newest(Some(newest));
                #[cfg(feature = "metrics")]
                let outcome = {
                    let mut completed = crate::graphics::GpuCompletions::EMPTY;
                    completed.push(FrameGpuCost {
                        frame_id: 6,
                        cost: Duration::from_micros(2_400),
                    });
                    completed.push(newest);
                    outcome.with_gpu_completions(completed)
                };
                outcome
            }
        }

        let mailbox = FrameMailbox::new();
        publish(&mailbox, snapshot(9));
        mailbox.shutdown();
        let wake = WakeSlot::new();
        render_loop(TaggedPresenter, &mailbox, &wake, &RenderTimings::default());
        assert_eq!(
            wake.take_gpu_frame_cost(),
            Some((7, Duration::from_micros(2_500))),
            "frame 7's cost, read at frame 9's present"
        );
        assert_eq!(wake.take_gpu_frame_cost(), None, "a take drains");
    }

    #[test]
    fn a_skipped_frame_keeps_the_last_gpu_cost() {
        use super::super::wake::WakeSlot;
        use crate::graphics::GpuCostSample;

        /// Presents one scripted outcome per frame and publishes the next
        /// frame from inside the present, so the loop takes every one; the
        /// last present shuts the mailbox down.
        struct ScriptedOutcomes {
            mailbox: Arc<FrameMailbox>,
            script: std::vec::IntoIter<SurfaceFrameOutcome>,
        }

        impl PresentFrame for ScriptedOutcomes {
            fn present_frame(&mut self, frame: &mut FrameSnapshot) -> SurfaceFrameOutcome {
                let outcome = self.script.next().expect("present script exhausted");
                if self.script.len() == 0 {
                    self.mailbox.shutdown();
                } else {
                    publish(&self.mailbox, snapshot(frame.frame_id + 1));
                }
                outcome
            }
        }

        let measured = GpuCostSample::Fresh(Duration::from_micros(900));
        let mailbox = Arc::new(FrameMailbox::new());
        publish(&mailbox, snapshot(1));
        let wake = WakeSlot::new();
        render_loop(
            ScriptedOutcomes {
                mailbox: Arc::clone(&mailbox),
                script: vec![
                    SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
                        .with_gpu_cost(measured),
                    SurfaceFrameOutcome::skipped(SlotOutcome::IdenticalComposite),
                    SurfaceFrameOutcome::skipped(SlotOutcome::SurfaceLost),
                    SurfaceFrameOutcome::skipped(SlotOutcome::Occluded),
                ]
                .into_iter(),
            },
            &mailbox,
            &wake,
            &RenderTimings::default(),
        );
        assert_eq!(
            wake.gpu_cost(),
            measured,
            "a skip touches no GPU, so it keeps the last submitted frame's sample"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn render_threads_run_at_user_interactive_qos() {
        let (tx, rx) = std_mpsc::channel();
        let handle = spawn_render_thread("kui-render-qos-test".to_owned(), move || {
            tx.send(kui_frame::qos::current_thread_is_user_interactive())
                .expect("test receiver alive");
        })
        .expect("spawn render thread");
        handle.join().expect("render thread body");
        assert!(
            rx.recv().expect("qos reported"),
            "V1-D16: the render thread runs at user-interactive QoS"
        );
    }

    /// ADR-047 rule 5: the render thread is a frame-path thread for its
    /// whole life.
    #[test]
    fn the_render_thread_is_marked_as_the_render_frame_path() {
        let (tx, rx) = std_mpsc::channel();
        let handle = spawn_render_thread("kui-render-mark-test".to_owned(), move || {
            tx.send(crate::metrics::counters::FramePath::current())
                .expect("receiver alive");
        })
        .expect("spawn");
        handle.join().expect("render thread");
        assert_eq!(
            rx.recv().expect("reported"),
            Some(crate::metrics::counters::FramePath::Render)
        );
    }

    #[test]
    fn an_empty_damage_skip_signals_no_retry() {
        assert_eq!(
            retries_for_script(vec![
                SurfaceFrameStatus::Skipped(SlotOutcome::IdenticalComposite),
                SurfaceFrameStatus::Submitted,
            ]),
            0,
            "nothing changed, so no re-produce is owed"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn an_empty_damage_skip_commits_skipped_empty_damage() {
        use crate::graphics::RenderStageStamps;
        use kui_frame::timings::{
            FrameOutcome, FrameStage, FrameTimings, PresentedSource, stamp_ns, timing_epoch,
        };

        let produced_at = timing_epoch() + Duration::from_secs(7);
        let dequeued_at = produced_at + Duration::from_micros(300);
        let diffed_at = dequeued_at + Duration::from_micros(80);
        let timings = observed_timings();
        // The frame's produce slot is demanded. Only its terminal outcome
        // decides whether that slot closes missed or current.
        let slot = timings.note_produced(produced_at);

        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        let mut frame = snapshot(8);
        frame.timings = FrameTimings::new(8);
        frame.timings.slot_index = slot;
        mailbox.publish(frame, &collector).expect("mailbox is live");
        mailbox.shutdown();

        // As `Compositor::composite` builds it: the skip is decided after
        // the damage diff, so it always carries that stamp.
        let mut stamps = RenderStageStamps::new();
        stamps.damage_diffed = Some(diffed_at);
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::skipped_with(
                SlotOutcome::IdenticalComposite,
                stamps,
            )),
            &mailbox,
            &WakeSlot::new(),
            &ScriptedClock::new([dequeued_at]),
            &collector,
            &RenderTimings::observing(Arc::clone(&timings)),
        );

        assert_eq!(timings.ring().total_committed(), 1);
        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        let record = records[0];
        assert_eq!(record.frame_id, 8);
        assert_eq!(record.outcome, FrameOutcome::SkippedEmptyDamage);
        assert_eq!(
            record.stamp(FrameStage::DamageDiffed),
            Some(stamp_ns(diffed_at))
        );
        assert_eq!(record.stamp(FrameStage::PresentCalled), None);
        assert_eq!(record.presented_source, PresentedSource::None);
        // Read after the slot has closed.
        let counters = timings.link_slot_counters(produced_at + Duration::from_millis(50));
        assert_eq!(counters.frames_presented, 0);
        assert_eq!(counters.slots_presented, 0);
        assert_eq!(
            counters.slots_clean_skipped, 1,
            "the screen already shows this frame, so its slot is current"
        );
        assert_eq!(
            counters.slots_missed, 0,
            "an empty-damage frame is not a missed refresh"
        );
    }

    /// Presenter whose first `acquire` publishes `racer`, as a UI-thread
    /// publish that lands while the render thread blocks in acquire. Each
    /// present pops one scripted outcome and reports the presented frame id.
    struct RacingPresenter {
        mailbox: Arc<FrameMailbox>,
        metrics: Arc<crate::metrics::MetricsCollector>,
        timings: RenderTimings,
        racer: Option<FrameSnapshot>,
        script: std::vec::IntoIter<SurfaceFrameOutcome>,
        presented_tx: std_mpsc::Sender<u64>,
    }

    /// Publish `frame` as the UI thread does: a displaced publication is
    /// retired `Overwritten` and its shell recycled.
    fn publish_as_ui_thread(
        mailbox: &FrameMailbox,
        metrics: &crate::metrics::MetricsCollector,
        #[cfg_attr(not(feature = "metrics"), allow(unused_variables))] timings: &RenderTimings,
        frame: FrameSnapshot,
    ) {
        if let Ok(Some(displaced)) = mailbox.publish(frame, metrics) {
            #[cfg(feature = "metrics")]
            let displaced = retire_displaced(timings, displaced);
            mailbox.recycle_shell(displaced);
        }
    }

    impl PresentFrame for RacingPresenter {
        fn acquire(&mut self) {
            if let Some(newer) = self.racer.take() {
                publish_as_ui_thread(&self.mailbox, &self.metrics, &self.timings, newer);
            }
        }

        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            let outcome = self.script.next().expect("present script exhausted");
            self.presented_tx
                .send(snapshot.frame_id)
                .expect("test receiver alive");
            outcome
        }
    }

    #[test]
    fn the_newest_publication_wins_a_race_with_acquire() {
        let mailbox = Arc::new(FrameMailbox::new());
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        mailbox
            .publish(snapshot(1), &metrics)
            .expect("mailbox is live");
        let (presented_tx, presented_rx) = std_mpsc::channel();
        let presenter = RacingPresenter {
            mailbox: Arc::clone(&mailbox),
            metrics,
            timings: RenderTimings::default(),
            racer: Some(snapshot(2)),
            script: vec![SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)].into_iter(),
            presented_tx,
        };
        let consumer = Arc::clone(&mailbox);
        let handle = std::thread::spawn(move || {
            render_loop(
                presenter,
                &consumer,
                &WakeSlot::new(),
                &RenderTimings::default(),
            );
        });
        assert_eq!(
            presented_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a frame is presented"),
            2,
            "V1-D12: the take follows the acquire, so the publication that landed during the acquire is presented"
        );
        mailbox.shutdown();
        handle.join().expect("render loop exits");
        assert!(
            presented_rx.try_recv().is_err(),
            "the displaced frame 1 is never presented"
        );
    }

    /// Presenter whose first present publishes `racers` in turn, as UI
    /// publishes that land while the render thread presents a frame it
    /// already took, so the first racer is displaced before its own take.
    #[cfg(feature = "metrics")]
    struct PresentRacingPresenter {
        mailbox: Arc<FrameMailbox>,
        metrics: Arc<crate::metrics::MetricsCollector>,
        timings: RenderTimings,
        racers: Vec<FrameSnapshot>,
        presented_tx: std_mpsc::Sender<u64>,
    }

    #[cfg(feature = "metrics")]
    impl PresentFrame for PresentRacingPresenter {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            for racer in std::mem::take(&mut self.racers) {
                publish_as_ui_thread(&self.mailbox, &self.metrics, &self.timings, racer);
            }
            self.presented_tx
                .send(snapshot.frame_id)
                .expect("test receiver alive");
            SurfaceFrameOutcome::submitted_at(Instant::now())
        }
    }

    /// F-76: frame 2 carries frame 1's latch u, and frame 3 displaces it
    /// while frame 1 is still presenting, so frame 1's record is not in the
    /// ring when frame 2's displaced record is committed. Frame 1's u must
    /// still reach frame 1's record.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_presented_frame_keeps_its_latch_u_when_the_next_frame_is_displaced() {
        use kui_frame::timings::FrameOutcome;

        let mailbox = Arc::new(FrameMailbox::new());
        let collector = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        let carrying = |frame_id: u64, ui_ns: u64| {
            let mut frame = snapshot(frame_id);
            frame.latch_carry.set_ui(frame_id - 1, ui_ns);
            frame
        };
        mailbox
            .publish(snapshot(1), &collector)
            .expect("mailbox is live");
        let (presented_tx, presented_rx) = std_mpsc::channel();
        let presenter = PresentRacingPresenter {
            mailbox: Arc::clone(&mailbox),
            metrics: Arc::clone(&collector),
            timings: render_timings.clone(),
            racers: vec![carrying(2, 1_100_000), carrying(3, 2_200_000)],
            presented_tx,
        };
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_collector = Arc::clone(&collector);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                presenter,
                &loop_mailbox,
                &WakeSlot::new(),
                &SystemFrameClock,
                &loop_collector,
                &render_timings,
            );
        });
        for expected in [1, 3] {
            assert_eq!(
                presented_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("a frame is presented"),
                expected
            );
        }
        mailbox.shutdown();
        handle.join().expect("render loop exits");

        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        let mut terms: Vec<_> = records
            .iter()
            .map(|record| (record.frame_id, record.outcome, record.latch_ui_ns))
            .collect();
        terms.sort_by_key(|term| term.0);
        assert_eq!(
            terms,
            [
                (1, FrameOutcome::Submitted, Some(1_100_000)),
                (2, FrameOutcome::Overwritten, Some(2_200_000)),
                (3, FrameOutcome::Submitted, None),
            ]
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn every_publication_gets_exactly_one_terminal_outcome() {
        use kui_frame::timings::FrameOutcome;

        let mailbox = Arc::new(FrameMailbox::new());
        let collector = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        mailbox
            .publish(snapshot(1), &collector)
            .expect("mailbox is live");
        let (presented_tx, presented_rx) = std_mpsc::channel();
        let presenter = RacingPresenter {
            mailbox: Arc::clone(&mailbox),
            metrics: Arc::clone(&collector),
            timings: render_timings.clone(),
            racer: Some(snapshot(2)),
            script: vec![
                SurfaceFrameOutcome::skipped(SlotOutcome::IdenticalComposite),
                SurfaceFrameOutcome::submitted_at(Instant::now()),
            ]
            .into_iter(),
            presented_tx,
        };
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_collector = Arc::clone(&collector);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                presenter,
                &loop_mailbox,
                &WakeSlot::new(),
                &SystemFrameClock,
                &loop_collector,
                &render_timings,
            );
        });
        assert_eq!(
            presented_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("frame 2"),
            2
        );
        mailbox
            .publish(snapshot(3), &collector)
            .expect("mailbox is live");
        assert_eq!(
            presented_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("frame 3"),
            3
        );
        mailbox.shutdown();
        handle.join().expect("render loop exits");

        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.frame_id, record.outcome))
                .collect::<Vec<_>>(),
            [
                (1, FrameOutcome::Overwritten),
                (2, FrameOutcome::SkippedEmptyDamage),
                (3, FrameOutcome::Submitted)
            ]
        );
        assert!(
            records[1].swapped_after_acquire,
            "frame 2 displaced frame 1 while the render thread acquired"
        );
        assert!(!records[2].swapped_after_acquire);
        let delivery = collector.collect_present_submission_metrics();
        assert_eq!(delivery.published_frame_count, 3);
        assert_eq!(
            delivery.inflight_frame_count, 0,
            "every publication reached exactly one terminal outcome"
        );
    }

    /// One call the render loop made on [`RiderRacingPresenter`] or
    /// [`CheckingPresenter`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PresenterCall {
        /// `apply_surface_riders`, and whether the riders carried a resize
        /// and a present mode.
        ApplyRiders { resize: bool, mode: bool },
        /// `check` for `frame_id`, which answered `Identical` or not.
        Check { frame_id: u64, identical: bool },
        /// `retire_checked` for `frame_id`: a newer publication replaced it.
        Retire { frame_id: u64 },
        /// `acquire`: the first one, or a re-acquire after a late rider.
        Acquire,
        /// `present_frame` for `frame_id`, and whether a resize or a present
        /// mode still rode the snapshot. That happens only after
        /// [`LATE_RIDER_ROUNDS`] rounds; the compositor then applies it in
        /// its check, and re-acquires once in its render when the loop took
        /// the snapshot after the acquire.
        Present {
            frame_id: u64,
            late_resize: bool,
            late_mode: bool,
        },
    }

    /// `apply_surface_riders` with a resize and no present mode.
    const APPLY_RESIZE: PresenterCall = PresenterCall::ApplyRiders {
        resize: true,
        mode: false,
    };

    /// `present_frame` for `frame_id` with no rider left on the snapshot.
    const fn present_settled(frame_id: u64) -> PresenterCall {
        PresenterCall::Present {
            frame_id,
            late_resize: false,
            late_mode: false,
        }
    }

    /// Presenter that publishes a scripted racer from inside the n-th
    /// `apply_surface_riders` and the n-th `acquire`, as UI-thread publishes
    /// that land while the render thread configures the surface or waits
    /// for a drawable. It reports every call in order, so a test sees each
    /// re-acquire.
    struct RiderRacingPresenter {
        mailbox: Arc<FrameMailbox>,
        metrics: Arc<crate::metrics::MetricsCollector>,
        timings: RenderTimings,
        /// Published from inside the n-th `apply_surface_riders`.
        on_apply: VecDeque<Option<FrameSnapshot>>,
        /// Published from inside the n-th `acquire`.
        on_acquire: VecDeque<Option<FrameSnapshot>>,
        calls_tx: std_mpsc::Sender<PresenterCall>,
    }

    impl RiderRacingPresenter {
        fn record(&self, call: PresenterCall) {
            self.calls_tx.send(call).expect("test receiver alive");
        }

        /// Publish `racer`, if any, as the UI thread would.
        fn publish_racer(&self, racer: Option<FrameSnapshot>) {
            if let Some(newer) = racer {
                publish_as_ui_thread(&self.mailbox, &self.metrics, &self.timings, newer);
            }
        }
    }

    impl PresentFrame for RiderRacingPresenter {
        fn apply_surface_riders(&mut self, riders: SurfaceRiders) {
            self.record(PresenterCall::ApplyRiders {
                resize: riders.pending_geometry.is_some(),
                mode: riders.present_mode.is_some(),
            });
            let racer = self.on_apply.pop_front().flatten();
            self.publish_racer(racer);
        }

        fn acquire(&mut self) {
            self.record(PresenterCall::Acquire);
            let racer = self.on_acquire.pop_front().flatten();
            self.publish_racer(racer);
        }

        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.record(PresenterCall::Present {
                frame_id: snapshot.frame_id,
                late_resize: snapshot.pending_geometry.is_some(),
                late_mode: snapshot.present_mode.is_some(),
            });
            SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
        }
    }

    /// A resize rider for the rider-race tests.
    fn resize_rider(width: u32) -> PendingWindowGeometry {
        PendingWindowGeometry::new(
            WindowGeometry::from_logical_pixels(width, 240, 1.0),
            FullDamageReason::Resize,
        )
    }

    /// A snapshot carrying a resize rider.
    fn resizing(frame_id: u64) -> FrameSnapshot {
        let mut frame = snapshot(frame_id);
        frame.pending_geometry = Some(resize_rider(640));
        frame
    }

    /// Publish frame 1 carrying a resize and run the loop until it presents
    /// once, with `on_apply[n]` published from inside the n-th rider apply
    /// and `on_acquire[n]` from inside the n-th acquire. Returns the
    /// presenter's calls in order.
    fn run_rider_race(
        on_apply: Vec<Option<FrameSnapshot>>,
        on_acquire: Vec<Option<FrameSnapshot>>,
        metrics: &Arc<crate::metrics::MetricsCollector>,
        timings: &RenderTimings,
    ) -> Vec<PresenterCall> {
        let mailbox = Arc::new(FrameMailbox::new());
        let mut first = snapshot(1);
        first.pending_geometry = Some(resize_rider(320));
        mailbox.publish(first, metrics).expect("mailbox is live");
        let (calls_tx, calls_rx) = std_mpsc::channel();
        let presenter = RiderRacingPresenter {
            mailbox: Arc::clone(&mailbox),
            metrics: Arc::clone(metrics),
            timings: timings.clone(),
            on_apply: VecDeque::from(on_apply),
            on_acquire: VecDeque::from(on_acquire),
            calls_tx,
        };
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_metrics = Arc::clone(metrics);
        let loop_timings = timings.clone();
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                presenter,
                &loop_mailbox,
                &WakeSlot::new(),
                &SystemFrameClock,
                &loop_metrics,
                &loop_timings,
            );
        });
        let mut calls = Vec::new();
        loop {
            let call = calls_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the loop presents a frame");
            calls.push(call);
            if matches!(call, PresenterCall::Present { .. }) {
                break;
            }
        }
        mailbox.shutdown();
        handle.join().expect("render loop exits");
        calls.extend(calls_rx.try_iter());
        calls
    }

    #[test]
    fn surface_riders_apply_before_the_acquire() {
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        // The racer carries no rider. The resize already applied is not
        // folded into it, so nothing is applied again and the loop acquires
        // once.
        assert_eq!(
            run_rider_race(
                vec![Some(snapshot(2))],
                Vec::new(),
                &metrics,
                &RenderTimings::default()
            ),
            [APPLY_RESIZE, PresenterCall::Acquire, present_settled(2),]
        );
        // The racer carries its own resize, published during the configure:
        // a late rider. The take precedes the acquire (A9), so it hands the
        // rider back before any drawable is held: the loop applies it and
        // acquires once, and frame 2 then reaches `present_frame` with no
        // rider left.
        assert_eq!(
            run_rider_race(
                vec![Some(resizing(2))],
                Vec::new(),
                &metrics,
                &RenderTimings::default()
            ),
            [
                APPLY_RESIZE,
                APPLY_RESIZE,
                PresenterCall::Acquire,
                present_settled(2),
            ]
        );
    }

    #[test]
    fn a_publication_during_the_late_rider_re_acquire_is_the_one_presented() {
        // Codex review C-5, second round: frame 2 lands during the acquire,
        // carrying a resize. The loop applies it and acquires again; frame 3
        // lands during that re-acquire. The loop selects again after the
        // re-acquire, so frame 3 is presented, not the frame 2 it had in
        // view before the re-acquire.
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        assert_eq!(
            run_rider_race(
                Vec::new(),
                vec![Some(resizing(2)), Some(snapshot(3))],
                &metrics,
                &RenderTimings::default()
            ),
            [
                APPLY_RESIZE,
                PresenterCall::Acquire,
                APPLY_RESIZE,
                PresenterCall::Acquire,
                present_settled(3),
            ]
        );
    }

    /// A snapshot carrying a present-mode rider.
    fn mode_changing(frame_id: u64) -> FrameSnapshot {
        let mut frame = snapshot(frame_id);
        frame.present_mode = Some(wgpu::PresentMode::Immediate);
        frame
    }

    #[test]
    fn a_present_mode_published_during_the_acquire_is_applied_before_the_take() {
        // PF-6: a present-mode change reconfigures the surface as a resize
        // does, so it is a late rider too. Frame 2 lands during the acquire
        // carrying only a present mode: the loop applies it and acquires
        // again, and frame 2 reaches `present_frame` with no rider left.
        // Taken with the mode still on it, the composite would reconfigure
        // after the acquire and drop the drawable the loop waited for.
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        assert_eq!(
            run_rider_race(
                Vec::new(),
                vec![Some(mode_changing(2))],
                &metrics,
                &RenderTimings::default()
            ),
            [
                APPLY_RESIZE,
                PresenterCall::Acquire,
                PresenterCall::ApplyRiders {
                    resize: false,
                    mode: true
                },
                PresenterCall::Acquire,
                present_settled(2),
            ]
        );
    }

    #[test]
    fn late_riders_are_bounded_so_a_resize_stream_still_presents() {
        // A resize lands during every acquire: one more than the loop
        // re-selects for. After `LATE_RIDER_ROUNDS` rounds the loop takes
        // the newest frame with its rider still on it; the compositor
        // applies that rider in its check and re-acquires once in its
        // render.
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let newest = LATE_RIDER_ROUNDS as u64 + 2;
        let on_acquire = (2..=newest)
            .map(|frame_id| Some(resizing(frame_id)))
            .collect();
        let calls = run_rider_race(Vec::new(), on_acquire, &metrics, &RenderTimings::default());
        let mut expected = vec![APPLY_RESIZE, PresenterCall::Acquire];
        for _ in 0..LATE_RIDER_ROUNDS {
            expected.extend([APPLY_RESIZE, PresenterCall::Acquire]);
        }
        expected.push(PresenterCall::Present {
            frame_id: newest,
            late_resize: true,
            late_mode: false,
        });
        assert_eq!(calls, expected);
    }

    #[test]
    fn late_riders_before_the_acquire_are_bounded_too() {
        // A resize lands during every configure before the acquire: one
        // more than `select_newest` re-selects for. After
        // `LATE_RIDER_ROUNDS` rounds it takes the newest frame with its
        // rider still on it, which the frame's check applies. No drawable
        // is held yet, so that configure drops none, and the loop acquires
        // once.
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let newest = LATE_RIDER_ROUNDS as u64 + 2;
        let on_apply = (2..=newest)
            .map(|frame_id| Some(resizing(frame_id)))
            .collect();
        let calls = run_rider_race(on_apply, Vec::new(), &metrics, &RenderTimings::default());
        let mut expected = vec![APPLY_RESIZE; LATE_RIDER_ROUNDS + 1];
        expected.extend([
            PresenterCall::Acquire,
            PresenterCall::Present {
                frame_id: newest,
                late_resize: true,
                late_mode: false,
            },
        ]);
        assert_eq!(calls, expected);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_rider_race_keeps_one_terminal_outcome_per_publication() {
        use kui_frame::timings::FrameOutcome;

        for racer_resize in [false, true] {
            let metrics = Arc::new(crate::metrics::MetricsCollector::new());
            let timings = observed_timings();
            let racer = if racer_resize {
                resizing(2)
            } else {
                snapshot(2)
            };
            run_rider_race(
                vec![Some(racer)],
                Vec::new(),
                &metrics,
                &RenderTimings::observing(Arc::clone(&timings)),
            );
            let mut records = Vec::new();
            timings.ring().read_since(0, 0, &mut records);
            assert_eq!(
                records
                    .iter()
                    .map(|record| (record.frame_id, record.outcome))
                    .collect::<Vec<_>>(),
                [(1, FrameOutcome::Overwritten), (2, FrameOutcome::Submitted)],
                "racer_resize={racer_resize}"
            );
            let delivery = metrics.collect_present_submission_metrics();
            assert_eq!(delivery.published_frame_count, 2);
            assert_eq!(
                delivery.inflight_frame_count, 0,
                "racer_resize={racer_resize}: every publication reached one terminal outcome"
            );
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_late_rider_re_acquire_keeps_one_terminal_outcome_per_publication() {
        use kui_frame::timings::FrameOutcome;

        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        run_rider_race(
            Vec::new(),
            vec![Some(resizing(2)), Some(snapshot(3))],
            &metrics,
            &RenderTimings::observing(Arc::clone(&timings)),
        );
        // Frame 1 is taken and checked before the acquire (A9). Frame 2 is
        // displaced in the mailbox during the re-acquire its rider forces,
        // before frame 3 replaces frame 1 after it.
        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.frame_id, record.outcome))
                .collect::<Vec<_>>(),
            [
                (2, FrameOutcome::Overwritten),
                (1, FrameOutcome::Overwritten),
                (3, FrameOutcome::Submitted)
            ]
        );
        assert!(
            records[2].swapped_after_acquire,
            "frame 3 replaced the checked frame 1 while the render thread configured and acquired"
        );
        let delivery = metrics.collect_present_submission_metrics();
        assert_eq!(delivery.published_frame_count, 3);
        assert_eq!(
            delivery.inflight_frame_count, 0,
            "every publication reached one terminal outcome"
        );
    }

    /// Presenter that answers `check` from a script (`Identical` for the
    /// frame ids in `identical`), publishes `on_acquire[n]` from inside the
    /// n-th acquire, and records every call, a rider apply only when the
    /// riders carry something. A present of an identical frame skips as the
    /// compositor's `render_checked` does.
    struct CheckingPresenter {
        mailbox: Arc<FrameMailbox>,
        metrics: Arc<crate::metrics::MetricsCollector>,
        timings: RenderTimings,
        identical: Vec<u64>,
        on_acquire: VecDeque<Option<FrameSnapshot>>,
        calls_tx: std_mpsc::Sender<PresenterCall>,
    }

    impl PresentFrame for CheckingPresenter {
        fn apply_surface_riders(&mut self, riders: SurfaceRiders) {
            let (resize, mode) = (
                riders.pending_geometry.is_some(),
                riders.present_mode.is_some(),
            );
            if resize || mode {
                self.calls_tx
                    .send(PresenterCall::ApplyRiders { resize, mode })
                    .expect("test receiver alive");
            }
        }

        fn check(&mut self, snapshot: &mut FrameSnapshot) -> CompositeCheck {
            let identical = self.identical.contains(&snapshot.frame_id);
            self.calls_tx
                .send(PresenterCall::Check {
                    frame_id: snapshot.frame_id,
                    identical,
                })
                .expect("test receiver alive");
            if identical {
                CompositeCheck::Identical
            } else {
                CompositeCheck::Changed
            }
        }

        fn retire_checked(&mut self, snapshot: &FrameSnapshot) {
            self.calls_tx
                .send(PresenterCall::Retire {
                    frame_id: snapshot.frame_id,
                })
                .expect("test receiver alive");
        }

        fn acquire(&mut self) {
            self.calls_tx
                .send(PresenterCall::Acquire)
                .expect("test receiver alive");
            if let Some(newer) = self.on_acquire.pop_front().flatten() {
                publish_as_ui_thread(&self.mailbox, &self.metrics, &self.timings, newer);
            }
        }

        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.calls_tx
                .send(present_settled(snapshot.frame_id))
                .expect("test receiver alive");
            if self.identical.contains(&snapshot.frame_id) {
                SurfaceFrameOutcome::skipped(SlotOutcome::IdenticalComposite)
            } else {
                SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
            }
        }
    }

    /// Publish frame 1, run the loop until it presents once, and return
    /// the presenter's calls in order and the wake slot's retry count.
    fn run_check(
        identical: Vec<u64>,
        on_acquire: Vec<Option<FrameSnapshot>>,
        metrics: &Arc<crate::metrics::MetricsCollector>,
        timings: &RenderTimings,
    ) -> (Vec<PresenterCall>, usize) {
        run_check_on(
            identical,
            on_acquire,
            metrics,
            timings,
            &Arc::new(SystemFrameClock),
        )
    }

    /// [`run_check`] on `clock`.
    fn run_check_on<C: FrameClock + Send + Sync + 'static>(
        identical: Vec<u64>,
        on_acquire: Vec<Option<FrameSnapshot>>,
        metrics: &Arc<crate::metrics::MetricsCollector>,
        timings: &RenderTimings,
        clock: &Arc<C>,
    ) -> (Vec<PresenterCall>, usize) {
        let mailbox = Arc::new(FrameMailbox::new());
        mailbox
            .publish(snapshot(1), metrics)
            .expect("mailbox is live");
        let (calls_tx, calls_rx) = std_mpsc::channel();
        let presenter = CheckingPresenter {
            mailbox: Arc::clone(&mailbox),
            metrics: Arc::clone(metrics),
            timings: timings.clone(),
            identical,
            on_acquire: VecDeque::from(on_acquire),
            calls_tx,
        };
        let wake = WakeSlot::new();
        let (loop_mailbox, loop_wake) = (Arc::clone(&mailbox), Arc::clone(&wake));
        let (loop_metrics, loop_timings) = (Arc::clone(metrics), timings.clone());
        let loop_clock = Arc::clone(clock);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                presenter,
                &loop_mailbox,
                &loop_wake,
                &*loop_clock,
                &loop_metrics,
                &loop_timings,
            );
        });
        let mut calls = Vec::new();
        loop {
            let call = calls_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the loop presents a frame");
            calls.push(call);
            if matches!(call, PresenterCall::Present { .. }) {
                break;
            }
        }
        mailbox.shutdown();
        handle.join().expect("render loop exits");
        calls.extend(calls_rx.try_iter());
        (calls, wake.retry_signals())
    }

    /// The system clock, counting its reads.
    #[derive(Default)]
    struct CountingClock {
        reads: std::sync::atomic::AtomicUsize,
    }

    impl FrameClock for CountingClock {
        fn now(&self) -> Instant {
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Instant::now()
        }
    }

    const fn checked(frame_id: u64, identical: bool) -> PresenterCall {
        PresenterCall::Check {
            frame_id,
            identical,
        }
    }

    #[test]
    fn an_identical_composite_acquires_nothing() {
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let (calls, retries) = run_check(vec![1], Vec::new(), &metrics, &RenderTimings::default());
        assert_eq!(calls, [checked(1, true), present_settled(1)]);
        assert_eq!(retries, 0, "an identical composite owes no re-produce");
    }

    #[test]
    fn an_identical_composite_reads_the_clock_only_to_start_its_check() {
        // The check's start is read before its answer is known. Nothing
        // after an identical answer is timed: the frame has no render
        // stage and no render cost. With `metrics` the loop also stamps the
        // wake for the slot (`Dequeued`) and the take (`TakeLatest`).
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let clock = Arc::new(CountingClock::default());
        let (calls, _) = run_check_on(
            vec![1],
            Vec::new(),
            &metrics,
            &RenderTimings::default(),
            &clock,
        );
        assert_eq!(calls, [checked(1, true), present_settled(1)]);
        let expected = if cfg!(feature = "metrics") { 3 } else { 1 };
        assert_eq!(
            clock.reads.load(std::sync::atomic::Ordering::Relaxed),
            expected
        );
    }

    #[test]
    fn a_changed_composite_is_checked_before_the_acquire() {
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let (calls, _) = run_check(Vec::new(), Vec::new(), &metrics, &RenderTimings::default());
        assert_eq!(
            calls,
            [
                checked(1, false),
                PresenterCall::Acquire,
                present_settled(1)
            ]
        );
    }

    #[test]
    fn a_publication_during_the_acquire_replaces_the_checked_frame() {
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let (calls, _) = run_check(
            Vec::new(),
            vec![Some(snapshot(2))],
            &metrics,
            &RenderTimings::default(),
        );
        assert_eq!(
            calls,
            [
                checked(1, false),
                PresenterCall::Acquire,
                PresenterCall::Retire { frame_id: 1 },
                checked(2, false),
                present_settled(2),
            ]
        );
    }

    #[test]
    fn a_late_rider_after_the_acquire_leaves_the_frame_it_replaces_unchecked() {
        // Frame 2 lands during the acquire carrying a resize. The take hands
        // the rider back and leaves frame 2 pending, so once the loop has
        // applied the rider and acquired again, frame 2 replaces frame 1.
        // Checking frame 1 again in between would diff a frame no one
        // renders.
        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let (calls, _) = run_check(
            Vec::new(),
            vec![Some(resizing(2))],
            &metrics,
            &RenderTimings::default(),
        );
        assert_eq!(
            calls,
            [
                checked(1, false),
                PresenterCall::Acquire,
                APPLY_RESIZE,
                PresenterCall::Acquire,
                PresenterCall::Retire { frame_id: 1 },
                checked(2, false),
                present_settled(2),
            ]
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_replaced_frame_keeps_one_terminal_outcome_and_counts_replaced() {
        use kui_frame::timings::FrameOutcome;

        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        run_check(
            Vec::new(),
            vec![Some(snapshot(2))],
            &metrics,
            &RenderTimings::observing(Arc::clone(&timings)),
        );
        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        assert_eq!(
            records
                .iter()
                .map(|record| (record.frame_id, record.outcome))
                .collect::<Vec<_>>(),
            [(1, FrameOutcome::Overwritten), (2, FrameOutcome::Submitted)]
        );
        assert!(records[1].swapped_after_acquire);
        let delivery = metrics.collect_present_submission_metrics();
        assert_eq!(delivery.published_frame_count, 2);
        assert_eq!(
            delivery.inflight_frame_count, 0,
            "every publication is terminal"
        );
        let counts = timings.slot_outcomes(Instant::now());
        assert_eq!(counts.get(SlotOutcome::Replaced), 1);
        assert_eq!(counts.get(SlotOutcome::Produced), 1);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn an_identical_composite_records_empty_damage_and_counts_identical() {
        use kui_frame::timings::FrameOutcome;

        let metrics = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        run_check(
            vec![1],
            Vec::new(),
            &metrics,
            &RenderTimings::observing(Arc::clone(&timings)),
        );
        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, FrameOutcome::SkippedEmptyDamage);
        assert_eq!(
            timings
                .slot_outcomes(Instant::now())
                .get(SlotOutcome::IdenticalComposite),
            1
        );
    }

    /// One call [`check_one_frame`], [`present_checked`] or [`apply_riders`]
    /// made on a [`RecordingTarget`].
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum TargetCall {
        PresentMode {
            mode: PresentMode,
            viewport: Size,
        },
        Resize {
            physical: (u32, u32),
            logical: Size,
            reason: FullDamageReason,
        },
        FullDamage {
            size: Size,
            reason: FullDamageReason,
        },
        Background(Color),
        /// `check_damage`, and whether a reconfiguring rider was still on
        /// the snapshot then.
        Check {
            frame_id: u64,
            rider_left: bool,
        },
        /// `render_checked` for `frame_id`.
        Render {
            frame_id: u64,
        },
        Submitted(SurfaceFrameStatus),
    }

    /// Stands in for the compositor behind [`FrameTarget`]: it records
    /// every call in order, its check answers `Changed`, and its render
    /// returns `status`.
    struct RecordingTarget {
        status: SurfaceFrameStatus,
        calls: Vec<TargetCall>,
    }

    impl RecordingTarget {
        const fn new(status: SurfaceFrameStatus) -> Self {
            Self {
                status,
                calls: Vec::new(),
            }
        }
    }

    impl FrameTarget for RecordingTarget {
        fn reconfigure_present_mode(&mut self, mode: PresentMode, viewport: Size) {
            self.calls.push(TargetCall::PresentMode { mode, viewport });
        }

        fn resize(
            &mut self,
            physical_width: u32,
            physical_height: u32,
            logical_size: Size,
            reason: FullDamageReason,
        ) {
            self.calls.push(TargetCall::Resize {
                physical: (physical_width, physical_height),
                logical: logical_size,
                reason,
            });
        }

        fn mark_full_damage(&mut self, size: Size, reason: FullDamageReason) {
            self.calls.push(TargetCall::FullDamage { size, reason });
        }

        fn set_background(&mut self, background: Color) {
            self.calls.push(TargetCall::Background(background));
        }

        fn check_damage(&mut self, snapshot: &FrameSnapshot) -> CompositeCheck {
            self.calls.push(TargetCall::Check {
                frame_id: snapshot.frame_id,
                rider_left: SurfaceRiders::ride(snapshot),
            });
            CompositeCheck::Changed
        }

        fn render_checked(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.calls.push(TargetCall::Render {
                frame_id: snapshot.frame_id,
            });
            SurfaceFrameOutcome::for_test(self.status)
        }

        fn on_frame_submitted(&mut self, status: SurfaceFrameStatus) {
            self.calls.push(TargetCall::Submitted(status));
        }
    }

    /// The `resize` call that applying `rider` makes.
    fn resize_call(rider: PendingWindowGeometry) -> TargetCall {
        TargetCall::Resize {
            physical: rider.geometry.physical_size(),
            logical: rider.geometry.logical_size,
            reason: rider.damage_reason,
        }
    }

    #[test]
    fn riders_apply_the_present_mode_before_the_resize() {
        // PF-6: the V0 order. Both configure the surface; the resize comes
        // last so the surface ends at the new size in the new mode.
        let mut target = RecordingTarget::new(SurfaceFrameStatus::Submitted);
        let viewport = Size::new(320.0, 240.0);
        apply_riders(
            &mut target,
            SurfaceRiders {
                present_mode: Some(PresentMode::Fifo),
                pending_geometry: Some(resize_rider(640)),
                viewport,
            },
        );
        assert_eq!(
            target.calls,
            [
                TargetCall::PresentMode {
                    mode: PresentMode::Fifo,
                    viewport
                },
                resize_call(resize_rider(640)),
            ]
        );
    }

    #[test]
    fn riders_that_carry_nothing_touch_nothing() {
        let mut target = RecordingTarget::new(SurfaceFrameStatus::Submitted);
        apply_riders(&mut target, SurfaceRiders::default());
        assert_eq!(target.calls, []);
    }

    #[test]
    fn a_rider_left_on_the_snapshot_is_applied_before_its_composite() {
        // PF-6: after `LATE_RIDER_ROUNDS` rounds the newest frame is taken
        // with its riders still on it. `check_one_frame` is then the only
        // place that applies them: skipped, the surface would keep its old
        // size and mode until the next rider.
        let mut target = RecordingTarget::new(SurfaceFrameStatus::Submitted);
        let mut frame = resizing(7);
        frame.viewport = Size::new(320.0, 240.0);
        frame.present_mode = Some(PresentMode::Immediate);
        // The resize forces full damage for its viewport and subsumes this.
        frame.force_full_damage = Some(FullDamageReason::InitialFrame);
        check_one_frame(&mut target, &mut frame);
        let outcome = present_checked(&mut target, &mut frame);
        assert_eq!(
            target.calls,
            [
                TargetCall::PresentMode {
                    mode: PresentMode::Immediate,
                    viewport: Size::new(320.0, 240.0)
                },
                resize_call(resize_rider(640)),
                TargetCall::Check {
                    frame_id: 7,
                    rider_left: false
                },
                TargetCall::Render { frame_id: 7 },
                TargetCall::Submitted(SurfaceFrameStatus::Submitted),
            ]
        );
        assert_eq!(outcome.status(), SurfaceFrameStatus::Submitted);
    }

    #[test]
    fn forced_full_damage_is_marked_before_the_composite() {
        let mut target = RecordingTarget::new(SurfaceFrameStatus::Submitted);
        let mut frame = snapshot(8);
        frame.viewport = Size::new(320.0, 240.0);
        frame.force_full_damage = Some(FullDamageReason::Surface);
        check_one_frame(&mut target, &mut frame);
        present_checked(&mut target, &mut frame);
        assert_eq!(
            target.calls,
            [
                TargetCall::FullDamage {
                    size: Size::new(320.0, 240.0),
                    reason: FullDamageReason::Surface
                },
                TargetCall::Check {
                    frame_id: 8,
                    rider_left: false
                },
                TargetCall::Render { frame_id: 8 },
                TargetCall::Submitted(SurfaceFrameStatus::Submitted),
            ]
        );
    }

    #[test]
    fn a_background_change_is_applied_before_its_full_damage() {
        let mut target = RecordingTarget::new(SurfaceFrameStatus::Submitted);
        let mut frame = snapshot(10);
        frame.viewport = Size::new(320.0, 240.0);
        frame.background = Some(Color::rgb(10, 20, 30));
        frame.force_full_damage = Some(FullDamageReason::Background);
        check_one_frame(&mut target, &mut frame);
        assert_eq!(
            target.calls,
            [
                TargetCall::Background(Color::rgb(10, 20, 30)),
                TargetCall::FullDamage {
                    size: Size::new(320.0, 240.0),
                    reason: FullDamageReason::Background
                },
                TargetCall::Check {
                    frame_id: 10,
                    rider_left: false
                },
            ]
        );
        assert_eq!(frame.background, None, "the colour is applied once");
    }

    #[test]
    fn a_resize_does_not_drop_the_full_damage_a_background_change_rides() {
        // A taken resize subsumes forced full damage, but the background
        // rides inside that damage, so both must stay.
        let mut target = RecordingTarget::new(SurfaceFrameStatus::Submitted);
        let mut frame = snapshot(11);
        frame.viewport = Size::new(320.0, 240.0);
        frame.pending_geometry = Some(resize_rider(640));
        frame.background = Some(Color::rgb(1, 2, 3));
        frame.force_full_damage = Some(FullDamageReason::Background);
        apply_riders(&mut target, SurfaceRiders::take_from(&mut frame));
        check_one_frame(&mut target, &mut frame);
        assert_eq!(
            target.calls,
            [
                resize_call(resize_rider(640)),
                TargetCall::Background(Color::rgb(1, 2, 3)),
                TargetCall::FullDamage {
                    size: Size::new(320.0, 240.0),
                    reason: FullDamageReason::Background
                },
                TargetCall::Check {
                    frame_id: 11,
                    rider_left: false
                },
            ]
        );
    }

    #[test]
    fn the_damage_lifecycle_gets_the_composites_status() {
        // A skipped composite must reach `on_frame_submitted` as a skip, so
        // that its damage is retained for the next present.
        let skipped = SurfaceFrameStatus::Skipped(SlotOutcome::SurfaceLost);
        let mut target = RecordingTarget::new(skipped);
        let mut frame = snapshot(9);
        check_one_frame(&mut target, &mut frame);
        let outcome = present_checked(&mut target, &mut frame);
        assert_eq!(
            target.calls,
            [
                TargetCall::Check {
                    frame_id: 9,
                    rider_left: false
                },
                TargetCall::Render { frame_id: 9 },
                TargetCall::Submitted(skipped),
            ]
        );
        assert_eq!(outcome.status(), skipped);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_swapped_frame_keeps_the_wake_for_the_slot_as_its_dequeued_stamp() {
        use crate::graphics::RenderStageStamps;
        use kui_frame::timings::{FrameStage, stamp_ns, timing_epoch};

        // PF-4: the thread wakes for frame 1 and acquires; frame 2 is
        // published during the acquire and is the one taken. `Dequeued`
        // stays the wake for the slot, which precedes frame 2's `Published`:
        // the acquire wait is measured from it, and moved to the take, the
        // frames with the longest waits would report none.
        let woke_at = timing_epoch() + Duration::from_secs(11);
        let published_at = woke_at + Duration::from_micros(300);
        let acquired_at = woke_at + Duration::from_micros(900);
        let taken_at = acquired_at + Duration::from_micros(20);
        let present_called_at = taken_at + Duration::from_micros(600);

        let mailbox = Arc::new(FrameMailbox::new());
        let collector = Arc::new(crate::metrics::MetricsCollector::new());
        let timings = observed_timings();
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        let mut first = snapshot(1);
        first.published_at = Some(
            woke_at
                .checked_sub(Duration::from_micros(100))
                .expect("in range"),
        );
        mailbox.publish(first, &collector).expect("mailbox is live");
        let mut racer = snapshot(2);
        racer.published_at = Some(published_at);
        racer.timings.set_stamp(FrameStage::Published, published_at);
        let mut stamps = RenderStageStamps::new();
        stamps.acquired = Some(acquired_at);
        stamps.present_called = Some(present_called_at);
        let (presented_tx, presented_rx) = std_mpsc::channel();
        let presenter = RacingPresenter {
            mailbox: Arc::clone(&mailbox),
            metrics: Arc::clone(&collector),
            timings: render_timings.clone(),
            racer: Some(racer),
            script: vec![SurfaceFrameOutcome::from_parts_for_test(
                SurfaceFrameStatus::Submitted,
                stamps,
            )]
            .into_iter(),
            presented_tx,
        };
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_collector = Arc::clone(&collector);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                presenter,
                &loop_mailbox,
                &WakeSlot::new(),
                &ScriptedClock::new([woke_at, taken_at]),
                &loop_collector,
                &render_timings,
            );
        });
        assert_eq!(
            presented_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("frame 2 is presented"),
            2
        );
        mailbox.shutdown();
        handle.join().expect("render loop exits");

        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        let record = records[0];
        assert_eq!(record.frame_id, 2);
        assert!(record.swapped_after_acquire);
        assert_eq!(
            record.stamp(FrameStage::Dequeued),
            Some(stamp_ns(woke_at)),
            "the wake for the slot, before frame 2 existed"
        );
        assert_eq!(
            record.stamp(FrameStage::Published),
            Some(stamp_ns(published_at))
        );
        assert_eq!(
            record.handoff_ns(),
            Some(0),
            "frame 2 never waited for the render thread to wake"
        );
        assert_eq!(
            record.span_ns(FrameStage::Dequeued, FrameStage::Acquired),
            Some(900_000),
            "the acquire wait keeps the thread's whole wait"
        );
        assert_eq!(
            record.render_cpu_ns(),
            Some(1_520_000),
            "wake to present call"
        );
        // The collector's render-thread time starts at the same wake, so on
        // a swapped frame it exceeds publish → present.
        let metrics = collector.collect();
        assert_eq!(
            metrics.render_thread_present_submission_total_time,
            Duration::from_micros(1_520)
        );
        assert_eq!(
            metrics.publish_to_present_submission_total_time,
            Duration::from_micros(1_220)
        );
    }

    /// Presenter that counts `acquire` calls and never presents.
    struct AcquireCountingPresenter {
        acquired: usize,
    }

    impl PresentFrame for AcquireCountingPresenter {
        fn acquire(&mut self) {
            self.acquired += 1;
        }

        fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            unreachable!("nothing is pending, so nothing is presented")
        }
    }

    #[test]
    fn a_selection_with_nothing_pending_acquires_nothing() {
        // The selection precedes every acquire (A9), so a loop that finds
        // nothing pending holds no drawable to release.
        let mut presenter = AcquireCountingPresenter { acquired: 0 };
        assert!(
            select_newest(&mut presenter, &FrameMailbox::new(), &SteppedClock::new()).is_none()
        );
        assert_eq!(presenter.acquired, 0, "nothing was acquired");
    }

    /// How long each [`TimedPresenter`] call takes on its clock.
    #[derive(Clone, Copy, Default)]
    struct CallTimes {
        /// Each configure: applying riders that carry a present mode or a
        /// resize, in the loop or in the check of a snapshot they still
        /// ride.
        configure: Duration,
        /// Each check: the damage diff, after any configure.
        check: Duration,
        /// Each acquire: under Fifo, the wait for a free drawable.
        acquire: Duration,
        /// A frame's render: from `present_frame`'s entry, after any
        /// re-acquire there, to the present call's return.
        render: Duration,
        /// The same, for a frame that reached `present_frame` with a rider
        /// still on it.
        render_after_rider: Duration,
        /// The work after the present call returned: renderer finalisation
        /// and the damage lifecycle.
        finalize: Duration,
    }

    /// One present on a [`TimedPresenter`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Shown {
        frame_id: u64,
        /// A resize or a present mode still rode the snapshot into its
        /// check.
        rider_left: bool,
        /// The render stage start the loop handed the snapshot.
        stage_start: Option<Instant>,
    }

    /// Presenter on a [`SteppedClock`]. Each call advances the clock by its
    /// [`CallTimes`], as the compositor's calls take real time, and a
    /// present returns the instant its present call returned. It holds a
    /// drawable as the compositor does: an acquire takes one, a configure
    /// drops it and a present spends it. A check applies a rider still on
    /// its snapshot, a configure, and a present with no drawable held
    /// acquires one first, as the compositor's render does. So a frame the
    /// loop took after the acquire with its rider still on it acquires
    /// again in its present, and one it took before the acquire does not.
    /// Each outcome reports the frame's render time as a fresh GPU cost, so
    /// a test can tell which frame's sample the loop noted.
    ///
    /// Racers are published from inside the n-th rider apply, the n-th
    /// acquire and the n-th present, and the last scripted present shuts
    /// the mailbox down, so the loop runs to its end on the test's thread.
    struct TimedPresenter<'a> {
        clock: &'a SteppedClock,
        mailbox: &'a FrameMailbox,
        metrics: &'a crate::metrics::MetricsCollector,
        times: CallTimes,
        /// Published from inside the n-th `apply_surface_riders`.
        on_apply: VecDeque<Option<FrameSnapshot>>,
        /// Published from inside the n-th `acquire`.
        on_acquire: VecDeque<Option<FrameSnapshot>>,
        /// Published from inside the n-th `present_frame`, once its present
        /// call returned: the next iteration's publication.
        on_present: VecDeque<Option<FrameSnapshot>>,
        /// Presents left before the mailbox shuts down.
        presents_left: usize,
        /// Whether a drawable is held.
        holds_drawable: bool,
        /// Each present, in order.
        presented: &'a Mutex<Vec<Shown>>,
    }

    impl TimedPresenter<'_> {
        fn publish_racer(&self, racer: Option<FrameSnapshot>) {
            if let Some(newer) = racer {
                publish_as_ui_thread(self.mailbox, self.metrics, &RenderTimings::default(), newer);
            }
        }

        /// Reconfigure the surface, which drops a held drawable.
        fn configure(&mut self) {
            self.clock.advance(self.times.configure);
            self.holds_drawable = false;
        }
    }

    impl PresentFrame for TimedPresenter<'_> {
        fn apply_surface_riders(&mut self, riders: SurfaceRiders) {
            if riders.present_mode.is_some() || riders.pending_geometry.is_some() {
                self.configure();
            }
            let racer = self.on_apply.pop_front().flatten();
            self.publish_racer(racer);
        }

        fn check(&mut self, snapshot: &mut FrameSnapshot) -> CompositeCheck {
            // The compositor's check applies a rider still on the snapshot.
            // This one leaves it on, so the present can log it.
            if SurfaceRiders::ride(snapshot) {
                self.configure();
            }
            self.clock.advance(self.times.check);
            CompositeCheck::Changed
        }

        fn acquire(&mut self) {
            self.clock.advance(self.times.acquire);
            self.holds_drawable = true;
            let racer = self.on_acquire.pop_front().flatten();
            self.publish_racer(racer);
        }

        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            if !self.holds_drawable {
                // A configure in the check dropped the drawable the loop
                // acquired, so the render acquires again.
                self.clock.advance(self.times.acquire);
            }
            self.holds_drawable = false;
            let rider_left = SurfaceRiders::ride(snapshot);
            let render = if rider_left {
                self.times.render_after_rider
            } else {
                self.times.render
            };
            let present_returned_at = self.clock.advance(render);
            self.clock.advance(self.times.finalize);
            self.presented
                .lock()
                .expect("presented log poisoned")
                .push(Shown {
                    frame_id: snapshot.frame_id,
                    rider_left,
                    stage_start: snapshot.render_started_at,
                });
            let next = self.on_present.pop_front().flatten();
            self.publish_racer(next);
            self.presents_left -= 1;
            if self.presents_left == 0 {
                self.mailbox.shutdown();
            }
            SurfaceFrameOutcome::submitted_at(present_returned_at)
                .with_gpu_cost(crate::graphics::GpuCostSample::Fresh(render))
        }
    }

    /// The scripted render time of a frame in the render-cost tests.
    const RENDER: Duration = Duration::from_micros(300);

    /// What [`run_timed`] saw.
    struct TimedRun {
        /// The clock's instant when the loop began.
        began: Instant,
        /// Each present, in order.
        presented: Vec<Shown>,
        wake: Arc<WakeSlot>,
    }

    /// Publish `first` and run the render loop on a [`TimedPresenter`]
    /// until it presented `presents` frames, with `on_apply[n]`,
    /// `on_acquire[n]` and `on_present[n]` published from inside the n-th
    /// call of each.
    fn run_timed(
        first: FrameSnapshot,
        times: CallTimes,
        on_apply: Vec<Option<FrameSnapshot>>,
        on_acquire: Vec<Option<FrameSnapshot>>,
        on_present: Vec<Option<FrameSnapshot>>,
        presents: usize,
    ) -> TimedRun {
        let clock = SteppedClock::new();
        let began = clock.now();
        let mailbox = FrameMailbox::new();
        let metrics = crate::metrics::MetricsCollector::new();
        mailbox.publish(first, &metrics).expect("mailbox is live");
        let wake = WakeSlot::new();
        let presented = Mutex::new(Vec::new());
        render_loop_with_clock(
            TimedPresenter {
                clock: &clock,
                mailbox: &mailbox,
                metrics: &metrics,
                times,
                on_apply: VecDeque::from(on_apply),
                on_acquire: VecDeque::from(on_acquire),
                on_present: VecDeque::from(on_present),
                presents_left: presents,
                holds_drawable: false,
                presented: &presented,
            },
            &mailbox,
            &wake,
            &clock,
            &metrics,
            &RenderTimings::default(),
        );
        TimedRun {
            began,
            presented: presented.into_inner().expect("presented log poisoned"),
            wake,
        }
    }

    /// Run `frame` through the render loop on a stepped clock, with each
    /// presenter call taking its [`CallTimes`], and return the render cost
    /// its presented feedback carried.
    fn render_cost_of(frame: FrameSnapshot, times: CallTimes) -> Option<Duration> {
        let run = run_timed(frame, times, Vec::new(), Vec::new(), Vec::new(), 1);
        assert_eq!(run.presented.len(), 1, "the frame is presented once");
        reported_render_cost(&run.wake)
    }

    /// The render cost on the newest presented feedback.
    fn reported_render_cost(wake: &super::super::wake::WakeSlot) -> Option<Duration> {
        wake.take_presented()
            .and_then(|presented| presented.render_cost)
            .map(|cost| cost.render)
    }

    #[test]
    fn the_render_cost_excludes_the_acquire_wait() {
        // The acquire wait is swapchain backpressure, not render work.
        // Counted in `r`, it would pull the window's late latch forward by
        // up to a refresh.
        assert_eq!(
            render_cost_of(
                snapshot(1),
                CallTimes {
                    acquire: Duration::from_millis(50),
                    render: RENDER,
                    ..CallTimes::default()
                }
            ),
            Some(RENDER),
            "r leaves out the acquire wait"
        );
    }

    #[test]
    fn the_render_cost_adds_the_check_and_leaves_out_the_acquire_wait() {
        let check = Duration::from_micros(150);
        let cost = render_cost_of(
            snapshot(1),
            CallTimes {
                check,
                acquire: Duration::from_millis(6),
                render: RENDER,
                ..CallTimes::default()
            },
        );
        assert_eq!(cost, Some(check + RENDER));
    }

    /// Presenter on a [`SteppedClock`] whose check takes `check` and whose
    /// acquire takes `acquire`, and that notes the render stage start each
    /// snapshot carries into its present.
    struct StageStartPresenter<'a> {
        clock: &'a SteppedClock,
        mailbox: &'a FrameMailbox,
        check: Duration,
        acquire: Duration,
        seen: &'a Mutex<Vec<Option<Instant>>>,
    }

    impl PresentFrame for StageStartPresenter<'_> {
        fn check(&mut self, _snapshot: &mut FrameSnapshot) -> CompositeCheck {
            self.clock.advance(self.check);
            CompositeCheck::Changed
        }

        fn acquire(&mut self) {
            self.clock.advance(self.acquire);
        }

        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            self.seen
                .lock()
                .expect("stage start log poisoned")
                .push(snapshot.render_started_at);
            self.mailbox.shutdown();
            SurfaceFrameOutcome::submitted_at(self.clock.advance(RENDER))
        }
    }

    #[test]
    fn the_render_stage_start_a_frame_carries_into_its_present_leaves_out_the_acquire_wait() {
        // PF-15: the frame's render budget r(T) runs from the same instant
        // its render cost does: the end of the selection, moved back by the
        // check's own time (A9). The loop stamps it on the snapshot, and the
        // compositor hands it to the renderer, whose population gate would
        // otherwise start its clock at the encode and forgive the damage
        // diff before it. The acquire wait between the check and the end of
        // the selection is swapchain backpressure, not render work.
        let clock = SteppedClock::new();
        let woke_at = clock.now();
        let check = Duration::from_micros(150);
        let acquire = Duration::from_millis(50);
        let mailbox = FrameMailbox::new();
        let metrics = crate::metrics::MetricsCollector::new();
        mailbox
            .publish(snapshot(1), &metrics)
            .expect("mailbox is live");
        let seen = Mutex::new(Vec::new());
        render_loop_with_clock(
            StageStartPresenter {
                clock: &clock,
                mailbox: &mailbox,
                check,
                acquire,
                seen: &seen,
            },
            &mailbox,
            &WakeSlot::new(),
            &clock,
            &metrics,
            &RenderTimings::default(),
        );
        assert_eq!(
            *seen.lock().expect("stage start log poisoned"),
            vec![Some(woke_at + acquire)],
            "the render stage holds the check's time and not the acquire wait"
        );
    }

    #[test]
    fn a_frame_that_replaced_the_checked_one_starts_its_stage_at_its_own_check() {
        // A9: frame 2 lands during the acquire and replaces frame 1, so the
        // loop checks frame 2 after the acquire. Frame 2's render stage and
        // its `r` hold its own check, and neither frame 1's check nor the
        // acquire wait between the two.
        let check = Duration::from_micros(150);
        let acquire = Duration::from_millis(50);
        let run = run_timed(
            snapshot(1),
            CallTimes {
                check,
                acquire,
                render: RENDER,
                ..CallTimes::default()
            },
            Vec::new(),
            vec![Some(snapshot(2))],
            Vec::new(),
            1,
        );
        assert_eq!(
            run.presented,
            [Shown {
                frame_id: 2,
                rider_left: false,
                // Frame 1's check and the acquire came first.
                stage_start: Some(run.began + check + acquire),
            }],
            "frame 2's stage starts where its own check began"
        );
        assert_eq!(
            reported_render_cost(&run.wake),
            Some(check + RENDER),
            "r holds frame 2's check alone"
        );
    }

    #[test]
    fn the_render_cost_excludes_the_rider_configure() {
        // The frame's resize is applied before its check, so `r`, which
        // starts at the end of the selection less the check, follows the
        // configure.
        assert_eq!(
            render_cost_of(
                resizing(1),
                CallTimes {
                    configure: Duration::from_millis(4),
                    render: RENDER,
                    ..CallTimes::default()
                }
            ),
            Some(RENDER),
            "r starts after the rider's configure"
        );
    }

    #[test]
    fn the_render_cost_ends_when_the_present_call_returns() {
        // PF-14: `present_frame` returns after the renderer's finalisation
        // and the damage lifecycle. That work is not on the path to the
        // screen, so it is not in `r`: counted there it would pull the late
        // latch earlier, onto older input.
        assert_eq!(
            render_cost_of(
                snapshot(1),
                CallTimes {
                    render: RENDER,
                    finalize: Duration::from_millis(5),
                    ..CallTimes::default()
                }
            ),
            Some(RENDER),
            "r ends at the present call's return, not at present_frame's"
        );
    }

    #[test]
    fn a_frame_that_still_carried_a_rider_notes_no_render_cost() {
        // PF-3: after `LATE_RIDER_ROUNDS` late-rider rounds the newest frame
        // is taken after the acquire with its rider still on it: its check
        // configures the surface, which drops the held drawable, and its
        // render acquires again inside `present_frame`. That is a configure
        // and swapchain backpressure, not render work, so such a frame must
        // leave `r` alone.
        //
        // Frame 1 is plain, and notes its cost. Frame 2, with a resize, is
        // published during frame 1's present. A resize then lands during
        // every acquire of the next iteration: one more than the loop
        // re-selects for.
        let newest = LATE_RIDER_ROUNDS as u64 + 3;
        let on_acquire = std::iter::once(None)
            .chain((3..=newest).map(|frame_id| Some(resizing(frame_id))))
            .collect();
        let run = run_timed(
            snapshot(1),
            CallTimes {
                configure: Duration::from_millis(4),
                check: Duration::ZERO,
                acquire: Duration::from_millis(8),
                render: RENDER,
                render_after_rider: Duration::from_micros(700),
                finalize: Duration::ZERO,
            },
            Vec::new(),
            on_acquire,
            vec![Some(resizing(2))],
            2,
        );
        assert_eq!(
            run.presented
                .iter()
                .map(|shown| (shown.frame_id, shown.rider_left))
                .collect::<Vec<_>>(),
            [(1, false), (newest, true)],
            "the second frame reached present_frame with its rider still on it"
        );
        assert_eq!(
            run.wake
                .take_presented()
                .map(|presented| (presented.frame_id, presented.render_cost)),
            Some((newest, None)),
            "the rider frame's configure and re-acquire never enter r: its feedback carries no \
             render cost, so the late latch never joins it"
        );
        assert_eq!(
            run.wake.gpu_cost(),
            crate::graphics::GpuCostSample::Fresh(Duration::from_micros(700)),
            "a configure does not touch the GPU's time: the rider frame's GPU cost sample is noted"
        );
    }

    #[test]
    fn a_frame_taken_before_the_acquire_with_its_rider_counts_the_configure_in_its_stage() {
        // A resize lands during every configure before the acquire: one
        // more than `select_newest` re-selects for. It then takes the
        // newest frame with its rider still on it, and the frame's check
        // configures the surface before the loop acquires. The stage start,
        // the end of the selection less the check, falls one acquire wait
        // after that check began: the configure counts against r(T), and
        // the acquire wait does not. The frame acquires once, and the
        // configure in its check keeps it out of `r` (PF-3).
        let configure = Duration::from_millis(1);
        let check = Duration::from_micros(150);
        let acquire = Duration::from_millis(50);
        let render_after_rider = Duration::from_micros(700);
        let newest = LATE_RIDER_ROUNDS as u64 + 2;
        let run = run_timed(
            resizing(1),
            CallTimes {
                configure,
                check,
                acquire,
                render: RENDER,
                render_after_rider,
                finalize: Duration::ZERO,
            },
            (2..=newest)
                .map(|frame_id| Some(resizing(frame_id)))
                .collect(),
            Vec::new(),
            Vec::new(),
            1,
        );
        // The loop applied frame 1's rider, then one per round.
        let rounds = u32::try_from(LATE_RIDER_ROUNDS).expect("a handful of rounds");
        let check_began = run.began + configure * (rounds + 1);
        assert_eq!(
            run.presented,
            [Shown {
                frame_id: newest,
                rider_left: true,
                stage_start: Some(check_began + acquire),
            }],
            "the frame's stage holds the configure in its check, and not the acquire wait"
        );
        let presented = run.wake.take_presented().expect("the frame's feedback");
        assert_eq!(
            presented.render_cost, None,
            "a frame whose check configured notes no r"
        );
        assert_eq!(
            presented.at,
            check_began + configure + check + acquire + render_after_rider,
            "the configure preceded the acquire, so the present acquired nothing more"
        );
    }

    /// Presenter whose `acquire` reads the scripted clock, so a test can
    /// tell on which side of the acquire the loop read it. Its check keeps
    /// the default and reads no clock.
    #[cfg(feature = "metrics")]
    struct ClockedAcquirePresenter<'a> {
        clock: &'a ScriptedClock,
    }

    #[cfg(feature = "metrics")]
    impl PresentFrame for ClockedAcquirePresenter<'_> {
        fn acquire(&mut self) {
            let _acquire_returned_at = self.clock.now();
        }

        fn present_frame(&mut self, _snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn the_wake_and_the_take_are_stamped_before_the_acquire() {
        use kui_frame::timings::{FrameStage, stamp_ns, timing_epoch};

        // V1-D21, A9: `Dequeued` is the wake and `TakeLatest` the take, and
        // for a frame no newer publication replaced both precede the
        // acquire. The loop reads the clock for the wake, the take and the
        // check's start and end; the presenter's acquire reads it after
        // them, so a stamp taken after the acquire gets the wrong instant.
        let woke_at = timing_epoch() + Duration::from_secs(9);
        let taken_at = woke_at + Duration::from_micros(20);
        let checked_at = taken_at + Duration::from_micros(30);
        let acquire_returned_at = checked_at + Duration::from_micros(400);
        let mailbox = FrameMailbox::new();
        let collector = crate::metrics::MetricsCollector::new();
        mailbox
            .publish(snapshot(1), &collector)
            .expect("mailbox is live");
        mailbox.shutdown();
        let timings = observed_timings();
        let clock = ScriptedClock::new([
            woke_at,
            taken_at,
            checked_at,
            checked_at,
            acquire_returned_at,
        ]);
        render_loop_with_clock(
            ClockedAcquirePresenter { clock: &clock },
            &mailbox,
            &WakeSlot::new(),
            &clock,
            &collector,
            &RenderTimings::observing(Arc::clone(&timings)),
        );

        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        assert_eq!(
            records[0].stamp(FrameStage::Dequeued),
            Some(stamp_ns(woke_at))
        );
        assert_eq!(
            records[0].stamp(FrameStage::TakeLatest),
            Some(stamp_ns(taken_at))
        );
    }

    /// Run one published frame through `render_loop` with `outcome`, and
    /// return the reasons the loop signalled and the presented feedback it
    /// left in the window's wake slot.
    fn presented_feedback_for(
        frame_id: u64,
        outcome: SurfaceFrameOutcome,
    ) -> (WakeReason, Option<kui_frame::Presented>) {
        let mailbox = Arc::new(FrameMailbox::new());
        publish(&mailbox, snapshot(frame_id));
        mailbox.shutdown();
        let wake = WakeSlot::new();
        let (presented_tx, _presented_rx) = std_mpsc::channel();
        render_loop(
            RacingPresenter {
                mailbox: Arc::clone(&mailbox),
                metrics: Arc::new(crate::metrics::MetricsCollector::new()),
                timings: RenderTimings::default(),
                racer: None,
                script: vec![outcome].into_iter(),
                presented_tx,
            },
            &mailbox,
            &wake,
            &RenderTimings::default(),
        );
        (wake.take(), wake.take_presented())
    }

    #[test]
    fn only_a_returned_present_reports_presented_feedback() {
        assert_eq!(
            presented_feedback_for(
                4,
                SurfaceFrameOutcome::skipped(SlotOutcome::IdenticalComposite)
            ),
            (WakeReason::NONE, None),
            "an empty-damage frame presents nothing and reports nothing"
        );
        let presented_at = Instant::now();
        let (reason, presented) =
            presented_feedback_for(5, SurfaceFrameOutcome::submitted_at(presented_at));
        assert_eq!(
            (
                reason,
                presented.map(|presented| (presented.frame_id, presented.at, presented.exact))
            ),
            (WakeReason::NONE, Some((5, presented_at, false))),
            "a returned present stores its present-call lower bound and signals nothing: the \
             feedback costs the window task no wake (PF-14)"
        );
        assert!(
            presented.is_some_and(|presented| presented.render_cost.is_some()),
            "and carries the frame's render cost"
        );
    }

    /// A returned present is the startup timeline's `FirstPresent` when it
    /// is the process's first.
    #[test]
    fn a_returned_present_stamps_first_present_on_the_startup_timeline() {
        use crate::metrics::startup::{StartupStage, StartupTimeline};

        presented_feedback_for(6, SurfaceFrameOutcome::submitted_at(Instant::now()));
        assert!(
            StartupTimeline::global()
                .elapsed(StartupStage::FirstPresent)
                .is_some()
        );
    }

    /// A publish is the startup timeline's `FirstPublish` when it is the
    /// process's first.
    #[test]
    fn a_publish_stamps_first_publish_on_the_startup_timeline() {
        use crate::metrics::startup::{StartupStage, StartupTimeline};

        let mut render_thread = RenderThread::spawn_with(
            FixedPresenter(SurfaceFrameStatus::Submitted),
            "startup-timeline-test",
            WakeSlot::new(),
            RenderTimings::default(),
        );
        render_thread.publish(snapshot(1));
        render_thread.shutdown_and_join();
        assert!(
            StartupTimeline::global()
                .elapsed(StartupStage::FirstPublish)
                .is_some()
        );
    }

    /// The repaint the render thread installs asks the window for a
    /// Paint-lane frame.
    #[test]
    fn a_repaint_request_signals_the_paint_lane() {
        let wake = WakeSlot::new();
        paint_request(&wake).request();
        assert_eq!(wake.take(), WakeReason::PAINT);
    }

    /// Scripted presenter that pops one status and the render work that
    /// frame deferred per dequeued frame.
    struct DeferringPresenter {
        script: std::vec::IntoIter<(SurfaceFrameStatus, RenderDeferrals)>,
        pending: RenderDeferrals,
        consumed_tx: std_mpsc::Sender<u64>,
    }

    impl PresentFrame for DeferringPresenter {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            let (status, deferrals) = self.script.next().expect("present script exhausted");
            self.pending = deferrals;
            self.consumed_tx
                .send(snapshot.frame_id)
                .expect("test receiver alive");
            SurfaceFrameOutcome::for_test(status)
        }

        fn take_render_deferrals(&mut self) -> RenderDeferrals {
            std::mem::take(&mut self.pending)
        }
    }

    /// Run `render_loop` over one frame that ends in `status` after
    /// deferring `deferrals`, and return the window's wake slot once the
    /// loop has stopped.
    fn wake_after_deferring(
        status: SurfaceFrameStatus,
        deferrals: RenderDeferrals,
    ) -> Arc<crate::app::wake::WakeSlot> {
        let mailbox = Arc::new(FrameMailbox::new());
        let wake = crate::app::wake::WakeSlot::new();
        let (consumed_tx, consumed_rx) = std_mpsc::channel();
        let presenter = DeferringPresenter {
            script: vec![(status, deferrals)].into_iter(),
            pending: RenderDeferrals::default(),
            consumed_tx,
        };
        let consumer = Arc::clone(&mailbox);
        let loop_wake = Arc::clone(&wake);
        let handle = std::thread::spawn(move || {
            render_loop(presenter, &consumer, &loop_wake, &RenderTimings::default());
        });
        publish(&mailbox, snapshot(1));
        consumed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("render loop must consume the published frame");
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        wake
    }

    fn deferring(fitting: bool, never_fits: bool) -> RenderDeferrals {
        let mut deferrals = RenderDeferrals::default();
        let region = crate::layout::Rect::from_xywh(0.0, 0.0, 8.0, 8.0);
        if fitting {
            deferrals.defer(region, false);
        }
        if never_fits {
            deferrals.defer(region, true);
        }
        deferrals
    }

    #[test]
    fn fitting_render_work_signals_deferred() {
        let wake = wake_after_deferring(SurfaceFrameStatus::Submitted, deferring(true, false));
        assert!(wake.take().contains(WakeReason::DEFERRED));
        assert_eq!(wake.deferrals_suppressed(), 0);
    }

    #[test]
    fn render_work_that_never_fits_is_counted_and_not_rearmed() {
        let wake = wake_after_deferring(SurfaceFrameStatus::Submitted, deferring(false, true));
        assert!(!wake.take().contains(WakeReason::DEFERRED));
        assert_eq!(wake.deferrals_suppressed(), 1);
    }

    #[test]
    fn a_frame_with_both_rearms_the_fitting_work_and_counts_the_rest() {
        let wake = wake_after_deferring(SurfaceFrameStatus::Submitted, deferring(true, true));
        assert!(wake.take().contains(WakeReason::DEFERRED));
        assert_eq!(wake.deferrals_suppressed(), 1);
    }

    #[test]
    fn a_skipped_frame_defers_nothing() {
        let wake = wake_after_deferring(
            SurfaceFrameStatus::Skipped(kui_frame::SlotOutcome::SurfaceLost),
            deferring(true, true),
        );
        let reasons = wake.take();
        assert!(reasons.contains(WakeReason::RETRY));
        assert!(!reasons.contains(WakeReason::DEFERRED));
        assert_eq!(wake.deferrals_suppressed(), 0);
    }

    /// A refresh period at 120 Hz, in ns.
    const PERIOD_NS: u64 = 8_333_333;

    /// When a scripted drawable's reading arrives, and what it says.
    #[derive(Clone, Copy)]
    #[cfg_attr(not(feature = "metrics"), allow(dead_code))]
    enum Arrival {
        /// `after` drains after the present, `offset_ns` after the frame's
        /// target.
        At { after: usize, offset_ns: u64 },
        /// `after` drains after the present, with no time (presentedTime 0).
        NoTime { after: usize },
        /// On the first drain after frame `frame` was presented.
        AfterFrame { frame: u64, offset_ns: u64 },
        /// Never.
        Never,
    }

    /// A presenter whose frames are presented in drawables 100 + frame id,
    /// and whose drawables' readings arrive as `arrival` says. With the
    /// window's timings (`metrics`), each drain first records what the
    /// newest record says, so a test sees what a reader saw while the
    /// reading was on its way.
    struct ReadingPresenter {
        arrival: fn(u64) -> Arrival,
        /// Readings on their way: drains left, drawable, instant.
        in_flight: Vec<(usize, u64, Option<Instant>)>,
        /// Readings for drawables no frame was presented in, sent once.
        strays: Vec<u64>,
        /// Readings for drawables the surface dropped unpresented, sent once.
        discards: Vec<u64>,
        /// Readings waiting for a frame: the frame, drawable, instant.
        after_frame: Vec<(u64, u64, Instant)>,
        /// From this frame on, frames are skipped (nothing presented).
        skip_from: Option<u64>,
        /// Readings the ring dropped, reported once.
        dropped: u64,
        /// From this frame on, the surface runs Immediate.
        immediate_from: Option<u64>,
        /// From this frame on, the surface's frame latency is 2.
        latency_2_from: Option<u64>,
        last_frame: u64,
        #[cfg(feature = "metrics")]
        timings: Option<Arc<crate::metrics::WindowTimings>>,
        /// The newest record's presented source at each drain.
        #[cfg(feature = "metrics")]
        seen: Arc<Mutex<Vec<(u64, kui_frame::timings::PresentedSource)>>>,
        /// How many drains had run when each frame was presented.
        drains: usize,
        drains_at_present: Arc<Mutex<Vec<usize>>>,
        consumed_tx: Option<std_mpsc::Sender<u64>>,
        /// What the next collect between presents returns, once.
        #[cfg(feature = "metrics")]
        harvest: Option<crate::graphics::GpuCompletions>,
        /// Model a sentinel per present: each finishes by the next poll,
        /// a present's or a collect's, which yields it once.
        gpu_sentinels: bool,
        /// Sentinels not yet yielded.
        gpu_pending: Vec<crate::graphics::FrameGpuCost>,
        /// How long before its target a frame's present call returns, and
        /// from which frame on another lead does.
        lead: Duration,
        lead_from: Option<(u64, Duration)>,
    }

    impl ReadingPresenter {
        /// A presenter that commits to no window's timings.
        fn bare(arrival: fn(u64) -> Arrival) -> Self {
            Self {
                arrival,
                in_flight: Vec::new(),
                strays: Vec::new(),
                discards: Vec::new(),
                after_frame: Vec::new(),
                skip_from: None,
                dropped: 0,
                immediate_from: None,
                latency_2_from: None,
                last_frame: 0,
                #[cfg(feature = "metrics")]
                timings: None,
                #[cfg(feature = "metrics")]
                seen: Arc::default(),
                drains: 0,
                drains_at_present: Arc::default(),
                consumed_tx: None,
                #[cfg(feature = "metrics")]
                harvest: None,
                gpu_sentinels: false,
                gpu_pending: Vec::new(),
                lead: Duration::from_millis(2),
                lead_from: None,
            }
        }

        /// The GPU cost the sentinel model gives frame `frame_id`.
        fn modelled_gpu_cost(frame_id: u64) -> Duration {
            Duration::from_micros(1_000 + frame_id)
        }

        /// A presenter whose loop commits to `timings`.
        #[cfg(feature = "metrics")]
        fn new(arrival: fn(u64) -> Arrival, timings: &Arc<crate::metrics::WindowTimings>) -> Self {
            Self {
                timings: Some(Arc::clone(timings)),
                ..Self::bare(arrival)
            }
        }

        /// The render timings a loop on this presenter commits to.
        fn render_timings(&self) -> RenderTimings {
            #[cfg(feature = "metrics")]
            if let Some(timings) = &self.timings {
                return RenderTimings::observing(Arc::clone(timings));
            }
            RenderTimings::default()
        }
    }

    impl PresentFrame for ReadingPresenter {
        fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
            let frame_id = snapshot.frame_id;
            let target = snapshot.target.expect("the frame has a target");
            self.last_frame = frame_id;
            self.drains_at_present
                .lock()
                .expect("drains")
                .push(self.drains);
            if self.skip_from.is_some_and(|from| frame_id >= from) {
                if let Some(tx) = &self.consumed_tx {
                    tx.send(frame_id).expect("test receiver alive");
                }
                return SurfaceFrameOutcome::skipped(SlotOutcome::IdenticalComposite);
            }
            match (self.arrival)(frame_id) {
                Arrival::At { after, offset_ns } => self.in_flight.push((
                    after,
                    100 + frame_id,
                    Some(target + Duration::from_nanos(offset_ns)),
                )),
                Arrival::NoTime { after } => self.in_flight.push((after, 100 + frame_id, None)),
                Arrival::AfterFrame { frame, offset_ns } => self.after_frame.push((
                    frame,
                    100 + frame_id,
                    target + Duration::from_nanos(offset_ns),
                )),
                Arrival::Never => {}
            }
            if let Some(tx) = &self.consumed_tx {
                tx.send(frame_id).expect("test receiver alive");
            }
            let lead = match self.lead_from {
                Some((from, lead)) if frame_id >= from => lead,
                _ => self.lead,
            };
            let outcome = SurfaceFrameOutcome::submitted_at(target - lead)
                .with_drawable(Some(100 + frame_id));
            if !self.gpu_sentinels {
                return outcome;
            }
            let finished = std::mem::take(&mut self.gpu_pending);
            self.gpu_pending.push(crate::graphics::FrameGpuCost {
                frame_id,
                cost: Self::modelled_gpu_cost(frame_id),
            });
            #[cfg(not(feature = "metrics"))]
            let outcome = outcome.with_gpu_newest(finished.last().copied());
            #[cfg(feature = "metrics")]
            let outcome = {
                let mut completed = crate::graphics::GpuCompletions::EMPTY;
                for cost in finished {
                    completed.push(cost);
                }
                outcome.with_gpu_completions(completed)
            };
            outcome
        }

        fn drain_presented(
            &mut self,
            mut each: impl FnMut(crate::graphics::DrawablePresented),
        ) -> u64 {
            self.drains += 1;
            #[cfg(feature = "metrics")]
            if let Some(timings) = &self.timings {
                let mut newest = Vec::new();
                timings.ring().latest(1, &mut newest);
                if let Some(record) = newest.first() {
                    self.seen
                        .lock()
                        .expect("seen")
                        .push((record.frame_id, record.presented_source));
                }
            }
            for drawable_id in self.strays.drain(..) {
                each(crate::graphics::DrawablePresented {
                    drawable_id,
                    at: Some(Instant::now()),
                    discarded: false,
                });
            }
            for drawable_id in self.discards.drain(..) {
                each(crate::graphics::DrawablePresented {
                    drawable_id,
                    at: None,
                    discarded: true,
                });
            }
            let last_frame = self.last_frame;
            let mut ready = Vec::new();
            self.after_frame.retain(|(frame, drawable_id, at)| {
                let due = last_frame >= *frame;
                if due {
                    ready.push((*drawable_id, *at));
                }
                !due
            });
            for (drawable_id, at) in ready {
                each(crate::graphics::DrawablePresented {
                    drawable_id,
                    at: Some(at),
                    discarded: false,
                });
            }
            // Readings due now arrive newest first: the join must not
            // depend on their order.
            let mut due = Vec::new();
            self.in_flight.retain_mut(|(after, drawable_id, at)| {
                *after = after.saturating_sub(1);
                if *after == 0 {
                    due.push((*drawable_id, *at));
                }
                *after > 0
            });
            for (drawable_id, at) in due.into_iter().rev() {
                each(crate::graphics::DrawablePresented {
                    drawable_id,
                    at,
                    discarded: false,
                });
            }
            std::mem::take(&mut self.dropped)
        }

        fn present_mode(&self) -> Option<PresentMode> {
            Some(match self.immediate_from {
                Some(from) if self.last_frame >= from => PresentMode::Immediate,
                _ => PresentMode::Fifo,
            })
        }

        fn frame_latency(&self) -> u32 {
            match self.latency_2_from {
                Some(from) if self.last_frame >= from => 2,
                _ => 0,
            }
        }

        #[cfg(feature = "metrics")]
        fn collect_gpu_completions(&mut self) -> crate::graphics::GpuCompletions {
            let mut completed = self.harvest.take().unwrap_or_default();
            for cost in self.gpu_pending.drain(..) {
                completed.push(cost);
            }
            completed
        }
    }

    /// Frame `frame_id`'s snapshot, aimed at refresh `frame_id` of a 120 Hz
    /// grid.
    fn aimed(frame_id: u64) -> FrameSnapshot {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut frame = snapshot(frame_id);
        let target = base + Duration::from_nanos(frame_id * PERIOD_NS);
        frame.target = Some(target);
        frame.native_period = Duration::from_nanos(PERIOD_NS);
        #[cfg(feature = "metrics")]
        {
            frame.timings = kui_frame::timings::FrameTimings::new(frame_id);
            frame.timings.set_link(
                target - Duration::from_nanos(PERIOD_NS),
                target,
                Duration::from_nanos(PERIOD_NS),
            );
        }
        frame
    }

    /// Run the render loop on `presenter`, with `wake` as the window's
    /// slot, until the returned mailbox shuts down: the mailbox, the
    /// consumed-frame receiver, and the loop thread.
    fn start_reading_loop(
        mut presenter: ReadingPresenter,
        wake: &Arc<WakeSlot>,
    ) -> (
        Arc<FrameMailbox>,
        std_mpsc::Receiver<u64>,
        std::thread::JoinHandle<()>,
    ) {
        let mailbox = Arc::new(FrameMailbox::new());
        let (consumed_tx, consumed_rx) = std_mpsc::channel();
        presenter.consumed_tx = Some(consumed_tx);
        let timings = presenter.render_timings();
        let consumer = Arc::clone(&mailbox);
        let wake = Arc::clone(wake);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                presenter,
                &consumer,
                &wake,
                &SteppedClock::new(),
                crate::metrics::metrics(),
                &timings,
            );
        });
        (mailbox, consumed_rx, handle)
    }

    /// Present `frames` one at a time, calling `before` ahead of each, then
    /// shut the loop down. Returns the window's wake slot.
    fn present_snapshots(
        presenter: ReadingPresenter,
        frames: impl IntoIterator<Item = FrameSnapshot>,
        before: impl Fn(u64, &WakeSlot),
    ) -> Arc<WakeSlot> {
        let wake = WakeSlot::new();
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &wake);
        for frame in frames {
            let frame_id = frame.frame_id;
            before(frame_id, &wake);
            publish(&mailbox, frame);
            let seen = consumed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("render loop must consume the published frame");
            assert_eq!(seen, frame_id);
        }
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        wake
    }

    /// Present frames 1..=`count`, aimed at a 120 Hz grid, one at a time,
    /// then shut the loop down. Returns the window's wake slot.
    fn present_frames(presenter: ReadingPresenter, count: u64) -> Arc<WakeSlot> {
        present_snapshots(presenter, (1..=count).map(aimed), |_, _| {})
    }

    #[cfg(feature = "metrics")]
    fn records(timings: &crate::metrics::WindowTimings) -> Vec<kui_frame::timings::FrameTimings> {
        let mut records = Vec::new();
        timings.ring().read_since(0, 0, &mut records);
        records
    }

    /// The plan's acceptance: once the layer reports a frame's drawable,
    /// the window gets that frame's presented event with `exact` set, at
    /// the drawable's own time, beside the commit-time lower bound. In
    /// every build.
    #[test]
    fn presented_is_exact_once_the_ring_reports() {
        let presenter = ReadingPresenter::bare(|_| Arrival::At {
            after: 1,
            offset_ns: 1_500_000,
        });
        let wake = present_frames(presenter, 1);
        let target = aimed(1).target.expect("target");
        let commit = wake.take_presented().expect("the commit-time feedback");
        assert!(!commit.exact, "the present call's return is a lower bound");
        assert_eq!(
            wake.take_presented_exact(),
            Some(kui_frame::Presented {
                frame_id: 1,
                at: target + Duration::from_micros(1_500),
                exact: true,
                render_cost: None,
            }),
            "the drawable's own time, flagged exact"
        );
    }

    /// A reading with no time never becomes an exact event.
    #[test]
    fn a_reading_with_no_time_gives_no_exact_event() {
        let presenter = ReadingPresenter::bare(|_| Arrival::NoTime { after: 1 });
        let wake = present_frames(presenter, 1);
        assert_eq!(wake.take_presented_exact(), None);
        assert_eq!(wake.latch_reserve(), None, "no exact time, no learned m");
    }

    /// Readings that land out of order leave the newest frame's exact
    /// event on the slot.
    #[test]
    fn the_exact_event_on_the_slot_is_the_newest_frames() {
        // Frame 1's reading comes after frame 2's.
        let presenter = ReadingPresenter::bare(|frame_id| {
            if frame_id == 1 {
                Arrival::AfterFrame {
                    frame: 3,
                    offset_ns: 0,
                }
            } else {
                Arrival::At {
                    after: 1,
                    offset_ns: 0,
                }
            }
        });
        let wake = present_frames(presenter, 3);
        assert_eq!(
            wake.take_presented_exact()
                .map(|presented| presented.frame_id),
            Some(3)
        );
    }

    /// The display depth reaches the window's wake slot in every build.
    #[test]
    fn the_display_depth_reaches_the_wake_slot() {
        let presenter = ReadingPresenter::bare(|_| Arrival::At {
            after: 1,
            offset_ns: 2 * PERIOD_NS,
        });
        let wake = present_frames(presenter, kui_frame::MIN_DEPTH_SAMPLES as u64);
        assert_eq!(wake.display_depth(), Some(2));
    }

    /// In every build, the last frame of a burst gets its exact event on a
    /// timed wake, with no frame after it.
    #[test]
    fn the_last_frame_of_a_burst_gets_its_exact_event_with_no_further_frame() {
        let presenter = ReadingPresenter::bare(|_| Arrival::At {
            after: 2,
            offset_ns: 0,
        });
        let wake = WakeSlot::new();
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &wake);
        publish(&mailbox, aimed(1));
        consumed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("render loop must consume the published frame");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut exact = None;
        while exact.is_none() && Instant::now() < deadline {
            exact = wake.take_presented_exact();
            std::thread::sleep(Duration::from_millis(5));
        }
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert_eq!(exact.map(|presented| presented.frame_id), Some(1));
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn the_record_is_exact_once_the_ring_reports() {
        use kui_frame::timings::{PresentedSource, stamp_ns};

        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 1_500_000,
            },
            &timings,
        );
        present_frames(presenter, 1);
        let record = records(&timings)[0];
        assert_eq!(
            record.presented_source,
            PresentedSource::DrawablePresentedTime
        );
        let target = kui_frame::timings::instant_from_stamp_ns(record.link_target).expect("target");
        assert_eq!(
            record.presented_ns,
            stamp_ns(target + Duration::from_micros(1_500)),
            "the drawable's own time replaces the present-call bound"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_late_reading_finds_its_frame_and_the_lower_bound_shows_until_then() {
        use kui_frame::timings::PresentedSource;

        let timings = observed_timings();
        // Each reading arrives three drains (a frame and a half) late.
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 3,
                offset_ns: 2 * PERIOD_NS,
            },
            &timings,
        );
        let seen = Arc::clone(&presenter.seen);
        present_frames(presenter, 4);
        // The drain right after frame 1's commit saw it with its bound.
        assert_eq!(
            seen.lock().expect("seen")[0],
            (1, PresentedSource::PresentCallLowerBound),
            "a reader sees the lower bound while the reading is on its way"
        );
        let records = records(&timings);
        let sources: Vec<_> = records.iter().map(|r| r.presented_source).collect();
        assert_eq!(
            sources[..3],
            [PresentedSource::DrawablePresentedTime; 3],
            "each late reading amends its own frame"
        );
        assert_eq!(timings.presented_counters().unmatched, 0);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn readings_out_of_order_each_join_their_own_frame() {
        use kui_frame::timings::stamp_ns;

        let timings = observed_timings();
        // Frames 1 and 2's readings arrive in the same drain, after frame
        // 2's present.
        let presenter = ReadingPresenter::new(
            |frame_id| {
                if frame_id == 1 {
                    Arrival::AfterFrame {
                        frame: 2,
                        offset_ns: 1_000_000,
                    }
                } else {
                    Arrival::At {
                        after: 1,
                        offset_ns: frame_id * 1_000_000,
                    }
                }
            },
            &timings,
        );
        present_frames(presenter, 2);
        for record in records(&timings) {
            let target =
                kui_frame::timings::instant_from_stamp_ns(record.link_target).expect("target");
            assert_eq!(
                record.presented_ns,
                stamp_ns(target + Duration::from_nanos(record.frame_id * 1_000_000)),
                "frame {}",
                record.frame_id
            );
        }
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_reading_with_no_time_keeps_the_lower_bound_and_says_so() {
        use kui_frame::timings::{FrameStage, PresentedSource};

        let timings = observed_timings();
        let presenter = ReadingPresenter::new(|_| Arrival::NoTime { after: 1 }, &timings);
        present_frames(presenter, 1);
        let record = records(&timings)[0];
        assert_eq!(record.presented_source, PresentedSource::DrawableMissing);
        assert_eq!(
            Some(record.presented_ns),
            record.stamp(FrameStage::PresentCalled),
            "a zero time is never taken as a time"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn readings_that_join_nothing_are_counted() {
        use kui_frame::timings::PresentedSource;

        let timings = observed_timings();
        let mut presenter = ReadingPresenter::new(|_| Arrival::Never, &timings);
        presenter.strays = vec![7, 8];
        presenter.dropped = 3;
        present_frames(presenter, 1);
        let counters = timings.presented_counters();
        assert_eq!(counters.unmatched, 2, "two drawables no frame used");
        assert_eq!(counters.dropped, 3, "what the ring dropped");
        assert_eq!(
            records(&timings)[0].presented_source,
            PresentedSource::PresentCallLowerBound,
            "a frame whose reading never came keeps its bound"
        );
    }

    /// A drawable the surface dropped without a present still reports, with
    /// no time; it is counted as a discard, not as a failed join.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_reading_from_a_dropped_drawable_counts_as_a_discard() {
        let timings = observed_timings();
        let mut presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 1_000_000,
            },
            &timings,
        );
        presenter.discards = vec![41, 42];
        present_frames(presenter, 1);
        let counters = timings.presented_counters();
        assert_eq!(counters.discarded, 2);
        assert_eq!(counters.unmatched, 0, "a discard is not a failed join");
        assert_eq!(
            records(&timings)[0].presented_source,
            kui_frame::timings::PresentedSource::DrawablePresentedTime,
            "the presented frame still gets its own reading"
        );
    }

    /// A reading for a frame whose record is past the amend search is
    /// counted on its own.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_reading_past_the_record_search_counts_as_amend_missed() {
        let timings = observed_timings();
        const FRAMES: u64 = crate::metrics::GPU_AMEND_SCAN as u64 + 3;
        let frames = FRAMES;
        let mut presenter = ReadingPresenter::new(
            |frame_id| {
                if frame_id == 1 {
                    Arrival::AfterFrame {
                        frame: FRAMES,
                        offset_ns: 0,
                    }
                } else {
                    Arrival::Never
                }
            },
            &timings,
        );
        // Every later frame commits a skipped record, so frame 1's record
        // leaves the search while its drawable is still remembered.
        presenter.skip_from = Some(2);
        present_frames(presenter, frames);
        let counters = timings.presented_counters();
        assert_eq!(counters.amend_missed, 1);
        assert_eq!(counters.unmatched, 0);
    }

    /// Wait, up to two seconds, until every record carries its drawable's
    /// time.
    #[cfg(feature = "metrics")]
    fn wait_until_exact(timings: &crate::metrics::WindowTimings, count: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let records = records(timings);
            if records.len() == count
                && records.iter().all(|record| {
                    record.presented_source
                        == kui_frame::timings::PresentedSource::DrawablePresentedTime
                })
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// A reading that lands after the frame's commit is read on a timed
    /// wake: the last frame of a burst does not wait for the next frame.
    #[test]
    #[cfg(feature = "metrics")]
    fn the_last_frame_of_a_burst_gets_its_reading_with_no_further_frame() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 2,
                offset_ns: 1_000_000,
            },
            &timings,
        );
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &WakeSlot::new());
        publish(&mailbox, aimed(1));
        consumed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("render loop must consume the published frame");
        let exact = wait_until_exact(&timings, 1);
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert!(
            exact,
            "the reading reached the record with no frame after it"
        );
        assert_eq!(timings.presented_timed_wakes(), 1);
    }

    /// With every reading in by the commit, an idle window is never woken.
    #[test]
    #[cfg(feature = "metrics")]
    fn an_idle_window_with_nothing_outstanding_takes_no_timed_wake() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 1_000_000,
            },
            &timings,
        );
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &WakeSlot::new());
        for frame_id in 1..=3 {
            publish(&mailbox, aimed(frame_id));
            consumed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("render loop must consume the published frame");
        }
        // Many times the wait a pending reading would take.
        std::thread::sleep(Duration::from_millis(250));
        let wakes = timings.presented_timed_wakes();
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert_eq!(wakes, 0);
    }

    /// A reading that never comes costs one timed wake, not one per period.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_reading_that_never_comes_costs_one_timed_wake() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(|_| Arrival::Never, &timings);
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &WakeSlot::new());
        publish(&mailbox, aimed(1));
        consumed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("render loop must consume the published frame");
        std::thread::sleep(Duration::from_millis(300));
        let wakes = timings.presented_timed_wakes();
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert_eq!(wakes, 1, "at most one timed wake per burst");
    }

    /// A burst's last frame gets its GPU cost on the drawing thread's timed
    /// wake after the burst, which the readings take anyway, not at the
    /// next burst's first present; a cost lost meanwhile is counted.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_bursts_last_gpu_cost_lands_on_the_timed_wake_and_a_lost_one_counts() {
        use crate::graphics::{FrameGpuCost, GpuCompletions};

        let timings = observed_timings();
        let mut presenter = ReadingPresenter::new(|_| Arrival::Never, &timings);
        let mut harvest = GpuCompletions::EMPTY;
        harvest.push(FrameGpuCost {
            frame_id: 1,
            cost: Duration::from_micros(2_500),
        });
        // A cost measured for a frame whose record is gone.
        harvest.push(FrameGpuCost {
            frame_id: 999,
            cost: Duration::from_micros(2_600),
        });
        harvest.note_lost();
        presenter.harvest = Some(harvest);
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &WakeSlot::new());
        publish(&mailbox, aimed(1));
        consumed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("render loop must consume the published frame");
        std::thread::sleep(Duration::from_millis(300));
        let wakes = timings.presented_timed_wakes();
        let mut records = Vec::new();
        timings.ring().latest(1, &mut records);
        let lost = (timings.gpu_costs_unmeasured(), timings.gpu_costs_unplaced());
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert_eq!(wakes, 1, "the one timed wake of the burst");
        assert_eq!(
            records
                .iter()
                .map(|r| (r.frame_id, r.gpu_cost_ns))
                .collect::<Vec<_>>(),
            [(1, Some(2_500_000))],
            "frame 1's cost, read on the timed wake"
        );
        assert_eq!(
            lost,
            (1, 1),
            "the unmeasured cost and the one with no record, apart"
        );
    }

    /// A burst's last frame-tagged GPU cost reaches the wake slot in a
    /// build with `metrics` as in one without: there the collect on the
    /// timed wake after the burst takes it from the next present's poll.
    #[test]
    fn a_bursts_last_tagged_gpu_cost_reaches_the_wake_slot_in_every_build() {
        #[cfg(feature = "metrics")]
        let timings = observed_timings();
        #[cfg(feature = "metrics")]
        let mut presenter = ReadingPresenter::new(|_| Arrival::Never, &timings);
        #[cfg(not(feature = "metrics"))]
        let mut presenter = ReadingPresenter::bare(|_| Arrival::Never);
        presenter.gpu_sentinels = true;
        let wake = WakeSlot::new();
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &wake);
        let present = |frame_id| {
            publish(&mailbox, aimed(frame_id));
            consumed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("render loop must consume the published frame");
        };
        present(1);
        present(2);
        // The burst's one timed wake.
        std::thread::sleep(Duration::from_millis(300));
        present(3);
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert_eq!(
            wake.take_gpu_frame_cost(),
            Some((2, ReadingPresenter::modelled_gpu_cost(2))),
            "the burst's last frame, frame 2"
        );
    }

    /// A capture read while the window is idle, before any shutdown, finds
    /// every frame of the burst with its drawable's time.
    #[test]
    #[cfg(feature = "metrics")]
    fn a_capture_that_ends_while_idle_has_its_readings() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 2,
                offset_ns: 2 * PERIOD_NS,
            },
            &timings,
        );
        let (mailbox, consumed_rx, handle) = start_reading_loop(presenter, &WakeSlot::new());
        for frame_id in 1..=3 {
            publish(&mailbox, aimed(frame_id));
            consumed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("render loop must consume the published frame");
        }
        let exact = wait_until_exact(&timings, 3);
        mailbox.shutdown();
        handle.join().expect("render loop thread");
        assert!(exact, "every frame of the burst is exact while idle");
    }

    /// Readings are read after a frame's commit, never between the wake
    /// and the present.
    #[test]
    #[cfg(feature = "metrics")]
    fn readings_are_read_after_the_commit_never_before_the_present() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 1_000_000,
            },
            &timings,
        );
        let drains = Arc::clone(&presenter.drains_at_present);
        present_frames(presenter, 3);
        assert_eq!(
            *drains.lock().expect("drains"),
            [0, 1, 2],
            "one drain per frame, after its commit"
        );
    }

    /// A frame with input, aimed at refresh `frame_id`, its newest input
    /// 5 ms before its target.
    #[cfg(feature = "metrics")]
    fn aimed_with_input(frame_id: u64) -> FrameSnapshot {
        let mut frame = aimed(frame_id);
        let input = kui_frame::timings::stamp_ns(frame.target.expect("target"))
            - Duration::from_millis(5).as_nanos() as u64;
        frame.timings.input_count = 1;
        frame.timings.input_oldest_ns = input;
        frame.timings.input_newest_ns = input;
        frame.timings.input_newest_dequeued_ns = input;
        frame
    }

    /// The input-to-glass histograms hold exact readings only, fed when
    /// the reading lands; the present-call ones are fed at commit.
    #[test]
    #[cfg(feature = "metrics")]
    fn input_to_glass_holds_exact_readings_only() {
        let timings = observed_timings();
        // Frame 1 reaches the glass 2 ms after its target; frame 2 reports
        // no time; frame 3's reading never comes.
        let presenter = ReadingPresenter::new(
            |frame_id| match frame_id {
                1 => Arrival::At {
                    after: 1,
                    offset_ns: 2_000_000,
                },
                2 => Arrival::NoTime { after: 1 },
                _ => Arrival::Never,
            },
            &timings,
        );
        present_snapshots(presenter, (1..=3).map(aimed_with_input), |_, _| {});
        let latency = timings.input_latency();
        assert_eq!(latency.frames_with_input, 3);
        assert_eq!(latency.to_present_call_newest.sample_count(), 3);
        assert_eq!(latency.to_glass_newest.sample_count(), 1, "only frame 1");
        assert_eq!(latency.to_glass_oldest.sample_count(), 1);
        // Input 5 ms before the target, on the glass 2 ms after it: 7 ms;
        // the present call returned 2 ms before the target: 3 ms.
        let glass = latency.to_glass_newest.max_upper_bound_ns();
        assert!(glass >= 7_000_000, "{glass}");
        assert!(
            latency.to_present_call_newest.max_upper_bound_ns() < glass,
            "the glass comes after the present call"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_frame_whose_reading_never_comes_is_given_up() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(|_| Arrival::Never, &timings);
        let frames = kui_frame::PRESENTED_JOIN_CAPACITY as u64 + 2;
        present_frames(presenter, frames);
        assert_eq!(timings.presented_counters().given_up, 2);
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn the_display_depth_is_the_usual_refreshes_after_target() {
        let timings = observed_timings();
        // Three refreshes after the target, give or take a millisecond.
        let presenter = ReadingPresenter::new(
            |frame_id| Arrival::At {
                after: 1,
                offset_ns: 3 * PERIOD_NS - 1_000_000 + (frame_id % 3) * 1_000_000,
            },
            &timings,
        );
        let frames = kui_frame::MIN_DEPTH_SAMPLES as u64;
        present_frames(presenter, frames);
        assert_eq!(timings.display_depth(), Some(3));
    }

    /// A link the OS runs below the display's rate spans two refreshes per
    /// slot; the depth still counts the display's own refreshes.
    #[test]
    #[cfg(feature = "metrics")]
    fn the_display_depth_counts_native_refreshes_not_link_slots() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 3 * PERIOD_NS,
            },
            &timings,
        );
        let frames = (1..=kui_frame::MIN_DEPTH_SAMPLES as u64).map(|frame_id| {
            let mut frame = aimed(frame_id);
            let target = frame.target.expect("target");
            // The slot began two refreshes before its target.
            frame.timings.set_link(
                target - Duration::from_nanos(2 * PERIOD_NS),
                target,
                Duration::from_nanos(PERIOD_NS),
            );
            frame
        });
        present_snapshots(presenter, frames, |_, _| {});
        assert_eq!(
            timings.display_depth(),
            Some(3),
            "three refreshes, not 1.5 slots"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn the_display_depth_resets_on_a_present_mode_change() {
        let timings = observed_timings();
        let mut presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 3 * PERIOD_NS,
            },
            &timings,
        );
        let frames = kui_frame::MIN_DEPTH_SAMPLES as u64;
        presenter.immediate_from = Some(frames + 1);
        present_frames(presenter, frames + 5);
        assert_eq!(
            timings.display_depth(),
            None,
            "the depth under Fifo says nothing of Immediate"
        );
    }

    /// Readings of frames presented before a reset arrive after it and
    /// are left out: here they would carry the depth past the samples it
    /// needs, and they belong to the old mode. In every build.
    #[test]
    fn readings_from_before_a_depth_reset_are_left_out() {
        const OLD: u64 = kui_frame::PRESENTED_JOIN_CAPACITY as u64;
        // Under Fifo, frames 1..=OLD read nothing until the mode change.
        let mut presenter = ReadingPresenter::bare(|frame_id| {
            if frame_id <= OLD {
                Arrival::AfterFrame {
                    frame: OLD + 1,
                    offset_ns: 0,
                }
            } else {
                Arrival::At {
                    after: 1,
                    offset_ns: 0,
                }
            }
        });
        presenter.immediate_from = Some(OLD + 1);
        // One sample short of a depth after the reset.
        let after = kui_frame::MIN_DEPTH_SAMPLES as u64 - 1;
        let wake = present_frames(presenter, OLD + after);
        assert_eq!(
            wake.display_depth(),
            None,
            "{OLD} readings from before the reset joined the new depth"
        );
    }

    /// The window's hub follows the mode the frames are presented in, and
    /// counts the depth's changes: from none to three under Fifo, and back
    /// to none when Immediate resets it.
    #[test]
    #[cfg(feature = "metrics")]
    fn the_hub_reads_the_present_mode_and_the_depth_s_changes() {
        let timings = observed_timings();
        let mut presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 3 * PERIOD_NS,
            },
            &timings,
        );
        let frames = kui_frame::MIN_DEPTH_SAMPLES as u64;
        presenter.immediate_from = Some(frames + 1);
        present_frames(presenter, frames + 5);
        assert_eq!(timings.present_mode(), Some(PresentMode::Immediate));
        assert_eq!(timings.display_depth(), None);
        assert_eq!(
            timings.display_depth_changes(),
            2,
            "none to three under Fifo, then the reset to none"
        );
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn the_display_depth_resets_on_a_display_change() {
        let timings = observed_timings();
        let presenter = ReadingPresenter::new(
            |_| Arrival::At {
                after: 1,
                offset_ns: 2 * PERIOD_NS,
            },
            &timings,
        );
        let frames = kui_frame::MIN_DEPTH_SAMPLES as u64;
        present_snapshots(presenter, (1..=frames + 5).map(aimed), |frame_id, wake| {
            if frame_id == frames + 1 {
                wake.note_display_changed(2);
            }
        });
        assert_eq!(timings.display_depth(), None, "a new display, a new depth");
    }

    /// Frames before [`MISSED`] land on their target; from it on they land
    /// a refresh late.
    const MISSED: u64 = kui_frame::MIN_DEPTH_SAMPLES as u64 + 2;

    fn late_from_missed(frame_id: u64) -> Arrival {
        Arrival::At {
            after: 1,
            offset_ns: if frame_id >= MISSED { PERIOD_NS } else { 0 } + 20_000,
        }
    }

    /// Frames 1 to `last` with deadline V(k+1) − 4 ms, frame `costly`'s
    /// V(k+1) − 6 ms.
    fn reserve_frames(last: u64, costly: u64) -> impl Iterator<Item = FrameSnapshot> {
        (1..=last).map(move |frame_id| {
            let mut frame = aimed(frame_id);
            let m = Duration::from_millis(if frame_id == costly { 6 } else { 4 });
            frame.deadline = frame.target.map(|target| target - m);
            frame
        })
    }

    /// Present calls back 5 ms before V(k+1), and 4.5 ms from [`MISSED`]
    /// on: a late frame from it on came back later than every clean one,
    /// so the lead filter leaves it a reserve miss.
    fn reserve_presenter(arrival: fn(u64) -> Arrival) -> ReadingPresenter {
        let mut presenter = ReadingPresenter::bare(arrival);
        presenter.lead = Duration::from_millis(5);
        presenter.lead_from = Some((MISSED, Duration::from_micros(4_500)));
        presenter
    }

    /// Frames for a new key to learn its depth and phase in after a change
    /// at `MISSED + 2`; until then it schedules with its ceiling.
    const RELEARNED: u64 = 2 * MISSED + 6;

    /// The learned reserve in the render loop, in every build. The first
    /// exact reading starts the window's m at 4 ms (120 Hz). Frame
    /// `MISSED` lands late with its present call back 0.5 ms before its
    /// deadline: a reserve miss, so m steps up at once to the 4.75 ms cap
    /// (1.25 m would be 5 ms). Frame `MISSED + 1`, in flight with the old
    /// m, misses too and moves nothing; frame `MISSED + 2`, back after its
    /// own deadline, is a cost miss and moves nothing.
    #[test]
    #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
    fn a_reserve_miss_on_the_glass_raises_the_windows_reserve() {
        let mut presenter = reserve_presenter(late_from_missed);
        #[cfg(feature = "metrics")]
        let timings = observed_timings();
        #[cfg(feature = "metrics")]
        {
            presenter.timings = Some(Arc::clone(&timings));
        }
        let frames = reserve_frames(MISSED + 2, MISSED + 2);
        let wake = present_snapshots(presenter, frames, |_, _| {});
        assert_eq!(wake.latch_reserve(), Some(kui_frame::RESERVE_CEILING_CAP));
        #[cfg(feature = "metrics")]
        {
            let report = timings.latch_reserve();
            let entry = report.entries[0].expect("the window's key");
            let counts = entry.counts();
            assert_eq!(
                (
                    counts.steps_up,
                    counts.reserve_misses,
                    counts.cost_misses,
                    counts.compositor_misses
                ),
                (1, 2, 1, 0),
                "{report:?}"
            );
            assert_eq!(report.current, Some(entry.key()));
        }
    }

    /// Until the window's phase is learned the wake slot carries the
    /// 4.75 ms ceiling, then m, 4 ms. Every present call comes back 4.5 ms
    /// before its target, so the frames late from `MISSED` on came back
    /// as early as the clean ones: compositor misses, which leave m.
    #[test]
    fn a_late_frame_back_as_early_as_the_clean_ones_leaves_the_reserve() {
        let mut presenter = ReadingPresenter::bare(late_from_missed);
        presenter.lead = Duration::from_micros(4_500);
        #[cfg(feature = "metrics")]
        let timings = observed_timings();
        #[cfg(feature = "metrics")]
        {
            presenter.timings = Some(Arc::clone(&timings));
        }
        let warming = std::cell::Cell::new(None);
        let frames = reserve_frames(MISSED + 1, 0);
        let wake = present_snapshots(presenter, frames, |frame_id, wake| {
            if frame_id == 10 {
                warming.set(wake.latch_reserve());
            }
        });
        assert_eq!(warming.get(), Some(kui_frame::RESERVE_CEILING_CAP));
        assert_eq!(wake.latch_reserve(), Some(Duration::from_millis(4)));
        #[cfg(feature = "metrics")]
        {
            let report = timings.latch_reserve();
            let counts = report.entries[0].expect("the window's key").counts();
            assert_eq!(
                (counts.reserve_misses, counts.compositor_misses),
                (0, 2),
                "{report:?}"
            );
        }
    }

    /// A display change restarts the depth and gives the new display its
    /// own reserve, which starts at 4 ms; the old one keeps its 4.75 ms.
    #[test]
    #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
    fn a_new_display_takes_its_own_reserve() {
        let mut presenter = reserve_presenter(|frame_id| {
            late_from_missed(if frame_id == MISSED { MISSED } else { 0 })
        });
        #[cfg(feature = "metrics")]
        let timings = observed_timings();
        #[cfg(feature = "metrics")]
        {
            presenter.timings = Some(Arc::clone(&timings));
        }
        let frames = reserve_frames(RELEARNED, 0);
        let wake = present_snapshots(presenter, frames, |frame_id, wake| {
            if frame_id == MISSED + 2 {
                wake.note_display_changed(2);
            }
        });
        assert_eq!(wake.latch_reserve(), Some(Duration::from_millis(4)));
        #[cfg(feature = "metrics")]
        {
            let report = timings.latch_reserve();
            let reserves: Vec<_> = report
                .entries
                .iter()
                .flatten()
                .map(|entry| (entry.key().display, entry.reserve()))
                .collect();
            assert_eq!(
                reserves,
                [
                    (0, kui_frame::RESERVE_CEILING_CAP),
                    (2, Duration::from_millis(4))
                ],
                "{report:?}"
            );
        }
    }

    /// A frame-latency change gives the new latency its own reserve too,
    /// which starts at 4 ms; the old latency keeps its 4.75 ms.
    #[test]
    fn a_new_frame_latency_takes_its_own_reserve() {
        let mut presenter = reserve_presenter(|frame_id| {
            late_from_missed(if frame_id == MISSED { MISSED } else { 0 })
        });
        presenter.latency_2_from = Some(MISSED + 2);
        #[cfg(feature = "metrics")]
        let timings = observed_timings();
        #[cfg(feature = "metrics")]
        {
            presenter.timings = Some(Arc::clone(&timings));
        }
        let wake = present_snapshots(presenter, reserve_frames(RELEARNED, 0), |_, _| {});
        assert_eq!(wake.latch_reserve(), Some(Duration::from_millis(4)));
        #[cfg(feature = "metrics")]
        {
            let report = timings.latch_reserve();
            let reserves: Vec<_> = report
                .entries
                .iter()
                .flatten()
                .map(|entry| (entry.key().frame_latency, entry.reserve()))
                .collect();
            assert_eq!(
                reserves,
                [
                    (0, kui_frame::RESERVE_CEILING_CAP),
                    (2, Duration::from_millis(4))
                ],
                "{report:?}"
            );
        }
    }

    /// The floor the window task stores on the wake slot reaches the
    /// reserve at the render thread's next drain: a 4.5 ms floor raises m
    /// from its 4 ms start.
    #[test]
    #[cfg(feature = "metrics")]
    fn the_wake_slots_floor_raises_the_windows_reserve() {
        let timings = observed_timings();
        let mut presenter = ReadingPresenter::new(|_| late_from_missed(0), &timings);
        presenter.lead = Duration::from_millis(5);
        let floor = Duration::from_micros(4_500);
        let frames = reserve_frames(MISSED + 2, 0);
        let wake = present_snapshots(presenter, frames, |frame_id, wake| {
            if frame_id == MISSED - 1 {
                wake.note_reserve_floor(floor);
            }
        });
        assert_eq!(wake.latch_reserve(), Some(floor));
        assert_eq!(timings.latch_reserve().floor, floor);
    }

    /// A geometry report the held frame was built at changes nothing; a
    /// size or scale that differs leaves the release to the window task.
    #[test]
    fn a_held_first_present_waits_for_a_rebuild_only_on_a_real_geometry_change() {
        let built_at = WindowGeometry::from_logical_pixels(400, 300, 1.0);
        let report = |geometry: Option<WindowGeometry>| {
            let mailbox = Arc::new(FrameMailbox::with_first_present_held(true));
            let release = FirstPresentRelease(Arc::clone(&mailbox));
            let mut hold = FirstPresentHold::new(Some(release), built_at);
            if let Some(geometry) = geometry {
                hold.note_geometry(geometry);
            }
            assert_eq!(hold.note_occluded(true), None, "an occluded report");
            let rebuild = hold.note_occluded(false);
            assert_eq!(hold.note_occluded(false), None, "only the first report");
            (rebuild, mailbox.is_shown())
        };
        assert_eq!(report(None), (Some(false), true));
        assert_eq!(report(Some(built_at)), (Some(false), true), "same geometry");
        assert_eq!(
            report(Some(WindowGeometry::from_logical_pixels(410, 300, 1.0))),
            (Some(true), false),
            "a new size"
        );
        assert_eq!(
            report(Some(built_at.with_scale_factor(2.0))),
            (Some(true), false),
            "a new scale"
        );
        let mut unheld = FirstPresentHold::new(None, built_at);
        unheld.note_geometry(WindowGeometry::from_logical_pixels(410, 300, 1.0));
        assert_eq!(unheld.note_occluded(false), None, "nothing held");
    }
}
