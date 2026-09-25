//! Per-window render thread: owns the [`Compositor`] and presents frames.
//!
//! The UI (tokio) thread produces [`FrameSnapshot`]s and hands them off via a
//! latest-wins [`FrameMailbox`] without blocking on the GPU. This dedicated
//! `std::thread` parks on the mailbox, then for each snapshot applies any
//! render-thread surface mutations that ride the frame (present mode, resize,
//! forced full damage), composites, and runs the post-present damage
//! lifecycle. Parking on the mailbox means zero CPU between frames; the loop
//! exits cleanly when the mailbox is shut down.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
#[cfg(feature = "metrics")]
use std::time::Instant;

use tokio::sync::mpsc;

use crate::graphics::{Compositor, SkipReason, SurfaceFrameOutcome, SurfaceFrameStatus};
use crate::render::FrameSnapshot;

use super::frame_mailbox::FrameMailbox;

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

impl RenderThread {
    /// Spawn the render thread, moving `compositor` onto it.
    ///
    /// Must be called after main-thread surface creation; the compositor
    /// crosses to the thread exactly once here. `window_id` only names the
    /// thread for debuggers/crash reports. `redraw_tx` is the producer's
    /// redraw channel: the render thread pings it to request a re-produce
    /// after a transiently skipped present (see [`render_loop`]).
    /// `present_retry` is the producer-shared flag set — before the ping —
    /// to tag that wake as a present retry: the producer's clean-frame
    /// gate must not skip the retry frame even though the tree is clean
    /// (audits C4 + C6). `timings` receives one FrameTimings record per
    /// published frame.
    pub(crate) fn spawn(
        compositor: Compositor,
        window_id: impl std::fmt::Debug,
        redraw_tx: mpsc::Sender<()>,
        present_retry: Arc<AtomicBool>,
        timings: RenderTimings,
    ) -> Self {
        let mailbox = Arc::new(FrameMailbox::new());
        let consumer = Arc::clone(&mailbox);
        #[cfg(feature = "metrics")]
        let loop_timings = timings.clone();
        #[cfg(not(feature = "metrics"))]
        let loop_timings = timings;
        let handle = std::thread::Builder::new()
            .name(format!("kui-render-{window_id:?}"))
            .spawn(move || {
                render_loop(
                    compositor,
                    &consumer,
                    &redraw_tx,
                    &present_retry,
                    &loop_timings,
                );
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

    /// Signal shutdown and join the render thread.
    ///
    /// Idempotent across the join: if the thread already exited (e.g. it
    /// panicked), `join` returns its result and we log a panic but never
    /// re-panic or deadlock. A second call is a no-op (the handle is taken).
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
    /// `wait_for_snapshot`.
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// Seam between the render loop and the GPU present path.
///
/// Production passes the [`Compositor`]; tests inject a scripted presenter
/// so the loop's skip-recovery policy is testable without a GPU surface.
trait PresentFrame {
    /// Present one dequeued snapshot, returning the surface frame status.
    ///
    /// Takes the snapshot mutably (audit C-017): the compositor's
    /// sparse-damage path may splice damage clears into the frame's own
    /// primitive buffer. The snapshot is spent after the call — the
    /// loop recycles it as a rider-clean shell either way.
    fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome;

    /// Move finished GPU frame timings into `out` (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    fn drain_gpu_frame_timings(&mut self, _out: &mut Vec<kui_frame::timings::GpuFrameTiming>) {}

    /// Whether GPU pass timing is active for this presenter (`gpu-timing`).
    #[cfg(feature = "gpu-timing")]
    fn gpu_timing_status(&self) -> crate::metrics::GpuTimingStatus {
        crate::metrics::GpuTimingStatus::NotCompiled
    }
}

/// Monotonic time seam for render-thread latency accounting.
///
/// Production uses [`Instant::now`]; tests provide exact scripted instants so
/// latency contracts never depend on sleeps or scheduler timing.
#[cfg(feature = "metrics")]
trait FrameClock {
    fn now(&self) -> std::time::Instant;
}

#[cfg(not(feature = "metrics"))]
trait FrameClock {}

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

#[cfg(feature = "metrics")]
impl FrameClock for SystemFrameClock {
    #[inline]
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
}

#[cfg(not(feature = "metrics"))]
impl FrameClock for SystemFrameClock {}

impl PresentFrame for Compositor {
    fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        present_one_frame(self, snapshot)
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
/// mailbox overwrite, returned present submission, or pre-submission surface
/// failure. A returned [`wgpu::Queue::present`] call contributes a
/// publish-to-present-submission sample when its monotonic timestamp exists.
/// This is only a scheduling boundary; WGPU exposes no portable compositor or
/// display-completion callback, so KUI does not claim input-to-photon latency.
///
/// Applies the render-thread surface mutations carried on each snapshot
/// (present mode, resize, forced full damage) *before* compositing, in that
/// order, so the frame is presented against the surface state it was recorded
/// for. A `Skipped` status retains damage (via
/// [`Compositor::on_frame_submitted`]); a *transient* skip (lost/outdated
/// swap chain, acquire timeout, validation failure) additionally pings the
/// producer's redraw channel — the skipped frame was already consumed from
/// the mailbox and the producer cleared `needs_render` at publish, so
/// without the ping nothing would ever re-present the dropped content on an
/// idle scene. The ping is latched: one retry per failure episode, re-armed
/// by the next returned present submission, so persistent failures cannot ping-pong
/// the producer. If the retried present also fails transiently, content stays
/// stale until the next external event — a deliberate storm guard; persistent
/// causes have event-driven recovery of their own. Occlusion skips never ping
/// — the UI thread stops producing while occluded, and the un-occlude event
/// re-renders with full damage — and they also end the current failure
/// episode, so a transient skip after visibility returns retries as a new
/// episode. Exits when the mailbox is shut down
/// ([`FrameMailbox::wait_for_snapshot`] returns `None`).
fn render_loop(
    presenter: impl PresentFrame,
    mailbox: &FrameMailbox,
    redraw_tx: &mpsc::Sender<()>,
    present_retry: &AtomicBool,
    timings: &RenderTimings,
) {
    render_loop_with_clock(
        presenter,
        mailbox,
        redraw_tx,
        present_retry,
        &SystemFrameClock,
        crate::metrics::metrics(),
        timings,
    );
}

fn render_loop_with_clock(
    mut presenter: impl PresentFrame,
    mailbox: &FrameMailbox,
    redraw_tx: &mpsc::Sender<()>,
    present_retry: &AtomicBool,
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
    // One re-produce request per failure episode: set when a transient
    // skip pings the producer, cleared by the next returned present submission.
    let mut retry_requested = false;
    while let Some(mut snapshot) = mailbox.wait_for_snapshot() {
        // A frame was dequeued from the mailbox — the UI thread parked it
        // here. Everything below is the GPU present path for this frame.
        #[cfg(feature = "metrics")]
        let render_thread_started_at = clock.now();
        #[cfg(feature = "metrics")]
        snapshot.timings.set_stamp(
            kui_frame::timings::FrameStage::Dequeued,
            render_thread_started_at,
        );
        #[cfg(not(feature = "metrics"))]
        let _ = (clock, metrics, timings);
        let outcome = presenter.present_frame(&mut snapshot);

        match outcome.status() {
            SurfaceFrameStatus::Submitted => {
                retry_requested = false;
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
            SurfaceFrameStatus::Skipped(SkipReason::Transient) => {
                #[cfg(feature = "metrics")]
                metrics.record_present_submission_failure();
                if !retry_requested {
                    retry_requested = true;
                    // Tag the wake BEFORE the ping (audits C4 + C6): the
                    // retry frame's tree is clean by construction, so the
                    // producer's clean-frame gate needs this flag to know
                    // it must still record + publish. Store-then-send
                    // orders the flag ahead of the wake.
                    present_retry.store(true, Ordering::Release);
                    // `try_send` on the bounded channel: if it is full a
                    // wake is already pending and the producer will run.
                    let _ = redraw_tx.try_send(());
                }
            }
            SurfaceFrameStatus::Skipped(SkipReason::Occluded) => {
                #[cfg(feature = "metrics")]
                metrics.record_present_submission_failure();
                // Occlusion hands recovery to the un-occlude full-damage
                // path, so it ends the current failure episode: a transient
                // failure after visibility returns must retry as a NEW
                // episode rather than be swallowed by a stale latch.
                retry_requested = false;
            }
        }
        #[cfg(feature = "metrics")]
        commit_render_timings(timings, snapshot.frame_id, &mut snapshot.timings, outcome);
        #[cfg(feature = "gpu-timing")]
        amend_gpu_timings(timings, &mut presenter, &mut gpu_frames);
        // Recycle the spent shell (audit C7): clean the riders — they
        // were applied to the surface above (or are being subsumed by
        // skip recovery) — and hand the buffers back so the producer
        // refills them instead of re-allocating the full primitive
        // stream next frame. The old elements drop on the producer
        // thread at `clear()` time, not here.
        snapshot.pending_geometry = None;
        snapshot.present_mode = None;
        snapshot.force_full_damage = None;
        #[cfg(feature = "metrics")]
        {
            snapshot.published_at = None;
            snapshot.timings = kui_frame::timings::FrameTimings::default();
        }
        mailbox.recycle_shell(snapshot);
    }
}

/// Copy the render-stage stamps and terminal outcome onto the frame's
/// record, apply the V0 presented-time fallback (present-call lower bound),
/// and commit the record to the window's FrameTimings.
#[cfg(feature = "metrics")]
fn commit_render_timings(
    timings: &RenderTimings,
    frame_id: u64,
    record: &mut kui_frame::timings::FrameTimings,
    outcome: SurfaceFrameOutcome,
) {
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
        SurfaceFrameStatus::Skipped(SkipReason::Transient) => FrameOutcome::SkippedTransient,
        SurfaceFrameStatus::Skipped(SkipReason::Occluded) => FrameOutcome::SkippedOccluded,
    };
    if record.outcome == FrameOutcome::Submitted {
        record.set_presented_lower_bound();
    }
    sink.commit_frame(*record);
}

/// Commit a latest-wins-displaced frame as `Overwritten`, and return its
/// shell with clean timings, ready for recycling.
#[cfg(feature = "metrics")]
fn retire_displaced(timings: &RenderTimings, mut displaced: FrameSnapshot) -> FrameSnapshot {
    if let Some(sink) = timings.sink() {
        let mut record = displaced.timings;
        record.frame_id = displaced.frame_id;
        record.outcome = kui_frame::timings::FrameOutcome::Overwritten;
        sink.commit_frame(record);
    }
    displaced.timings = kui_frame::timings::FrameTimings::default();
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

/// Present a single dequeued [`FrameSnapshot`]: apply the surface
/// mutations riding the frame (present mode / resize / forced full
/// damage), composite, and run the post-present damage lifecycle.
/// Returns the surface status so the loop can drive skip recovery.
fn present_one_frame(
    compositor: &mut Compositor,
    snapshot: &mut FrameSnapshot,
) -> SurfaceFrameOutcome {
    if let Some(mode) = snapshot.present_mode {
        compositor.reconfigure_present_mode(mode);
    }
    if let Some(pending) = snapshot.pending_geometry {
        let (physical_width, physical_height) = pending.geometry.physical_size();
        compositor.resize(
            physical_width,
            physical_height,
            pending.geometry.logical_size,
            pending.damage_reason,
        );
    } else if let Some(reason) = snapshot.force_full_damage {
        compositor.mark_full_damage(snapshot.viewport, reason);
    }

    // Damage diff + GPU submit + present, then the post-present damage
    // lifecycle (clear on present / retain on skip).
    let outcome = compositor.composite(snapshot);
    compositor.on_frame_submitted(outcome.status());
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "metrics")]
    use std::collections::VecDeque;
    #[cfg(feature = "metrics")]
    use std::sync::Mutex;
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;
    #[cfg(feature = "metrics")]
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
            self.instants
                .lock()
                .expect("scripted clock poisoned")
                .pop_front()
                .expect("scripted clock exhausted")
        }
    }

    #[cfg(feature = "metrics")]
    struct FixedPresenter(SurfaceFrameStatus);

    #[cfg(feature = "metrics")]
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

    /// Run `render_loop` against a scripted presenter, publishing one
    /// frame per script entry (waiting for each to be consumed before the
    /// next publish), then return how many re-produce pings the loop sent
    /// on the redraw channel and the producer-shared present-retry flag
    /// as the loop left it.
    fn pings_and_flag_for_script(script: Vec<SurfaceFrameStatus>) -> (usize, bool) {
        let mailbox = Arc::new(FrameMailbox::new());
        let (redraw_tx, mut redraw_rx) = mpsc::channel::<()>(16);
        let (consumed_tx, consumed_rx) = std_mpsc::channel();
        let frame_count = script.len() as u64;
        let presenter = ScriptedPresenter {
            script: script.into_iter(),
            consumed_tx,
        };
        let present_retry = Arc::new(AtomicBool::new(false));
        let retry_for_loop = Arc::clone(&present_retry);

        let consumer = Arc::clone(&mailbox);
        let handle = std::thread::spawn(move || {
            render_loop(
                presenter,
                &consumer,
                &redraw_tx,
                &retry_for_loop,
                &RenderTimings::default(),
            );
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

        // The loop has exited and dropped its sender; drain what it sent.
        let mut pings = 0;
        while redraw_rx.try_recv().is_ok() {
            pings += 1;
        }
        (pings, present_retry.load(Ordering::Acquire))
    }

    fn pings_for_script(script: Vec<SurfaceFrameStatus>) -> usize {
        pings_and_flag_for_script(script).0
    }

    #[test]
    fn transient_skip_requests_one_reproduce_ping() {
        // The skipped frame's content is otherwise lost: the mailbox is
        // empty, the producer cleared needs_render at publish, and no OS
        // event is coming. The loop must ask the producer for a frame.
        let pings = pings_for_script(vec![
            SurfaceFrameStatus::Skipped(SkipReason::Transient),
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(
            pings, 1,
            "a transient skip must ping the redraw channel exactly once",
        );
    }

    #[test]
    fn occluded_skip_does_not_request_a_reproduce() {
        // The OS will not present an invisible window; retrying is futile.
        // Recovery belongs to the un-occlude event (full-damage re-render).
        let pings = pings_for_script(vec![
            SurfaceFrameStatus::Skipped(SkipReason::Occluded),
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(pings, 0, "an occluded skip must not ping the producer");
    }

    #[test]
    fn repeated_transient_skips_latch_until_a_present_clears() {
        // Storm guard: one retry per failure episode. The second skip in a
        // row must NOT ping again (the latch is set); a returned present submission
        // clears the latch so the next episode retries again.
        let pings = pings_for_script(vec![
            SurfaceFrameStatus::Skipped(SkipReason::Transient), // ping 1
            SurfaceFrameStatus::Skipped(SkipReason::Transient), // latched
            SurfaceFrameStatus::Submitted,                      // clears latch
            SurfaceFrameStatus::Skipped(SkipReason::Transient), // ping 2
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(
            pings, 2,
            "skips must ping once per episode, re-armed by a present",
        );
    }

    #[test]
    fn occlusion_ends_the_retry_episode() {
        // Occlusion hands recovery to the un-occlude full-damage path, so
        // it must also end the current failure episode: a transient skip
        // after visibility returns is a NEW episode and must ping again,
        // not stay swallowed by a latch armed before the occlusion.
        let pings = pings_for_script(vec![
            SurfaceFrameStatus::Skipped(SkipReason::Transient), // ping 1
            SurfaceFrameStatus::Skipped(SkipReason::Occluded),  // ends the episode
            SurfaceFrameStatus::Skipped(SkipReason::Transient), // ping 2 (new episode)
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(
            pings, 2,
            "a transient skip after occlusion starts a new episode and must ping",
        );
    }

    #[test]
    fn submitted_frames_never_ping() {
        let pings = pings_for_script(vec![
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Submitted,
        ]);
        assert_eq!(
            pings, 0,
            "returned present submissions must not ping the producer"
        );
    }

    /// Audits C4 + C6: the retry ping must be TAGGED via the shared
    /// present-retry flag, set before the channel send. The producer's
    /// clean-frame gate treats the flag as render-forcing — without it,
    /// the retry frame (clean tree by construction) would be skipped,
    /// the loop's `retry_requested` latch would never re-ping, and the
    /// lost content would stay stale forever.
    #[test]
    fn transient_skip_sets_the_present_retry_flag_with_its_ping() {
        let (pings, flag) =
            pings_and_flag_for_script(vec![SurfaceFrameStatus::Skipped(SkipReason::Transient)]);
        assert_eq!(pings, 1, "transient skip pings once");
        assert!(
            flag,
            "the ping must be tagged: the present-retry flag is the gate's \
             only evidence that this clean-tree wake must still publish"
        );
    }

    /// Presents and occlusion skips never tag the flag — only the
    /// producer consumes it, and a stale tag would force-render an
    /// unnecessary frame.
    #[test]
    fn non_retry_outcomes_leave_the_flag_clear() {
        let (_, flag) = pings_and_flag_for_script(vec![
            SurfaceFrameStatus::Submitted,
            SurfaceFrameStatus::Skipped(SkipReason::Occluded),
        ]);
        assert!(!flag, "present/occlusion must not tag a present retry");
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

        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        let present_retry = AtomicBool::new(false);
        let outcome = match status {
            SurfaceFrameStatus::Submitted => SurfaceFrameOutcome::submitted_at(present_finished_at),
            SurfaceFrameStatus::Skipped(reason) => SurfaceFrameOutcome::skipped(reason),
        };
        let clock = ScriptedClock::new([render_started_at]);
        render_loop_with_clock(
            FixedOutcomePresenter(outcome),
            &mailbox,
            &redraw_tx,
            &present_retry,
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

        let clock = ScriptedClock::new([
            published_at + Duration::from_millis(6),
            published_at + Duration::from_millis(10),
            published_at + Duration::from_millis(25),
        ]);
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        render_loop_with_clock(
            FinalizeAwarePresenter { clock: &clock },
            &mailbox,
            &redraw_tx,
            &AtomicBool::new(false),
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
            SurfaceFrameStatus::Skipped(SkipReason::Transient),
            SurfaceFrameStatus::Skipped(SkipReason::Occluded),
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

        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        let present_retry = AtomicBool::new(false);
        let clock = ScriptedClock::new([base + Duration::from_millis(9)]);
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::submitted_at(
                base + Duration::from_millis(12),
            )),
            &mailbox,
            &redraw_tx,
            &present_retry,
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
        let present_retry = Arc::new(AtomicBool::new(false));
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        let loop_mailbox = Arc::clone(&mailbox);
        let loop_collector = Arc::clone(&collector);
        let loop_retry = Arc::clone(&present_retry);
        let handle = std::thread::spawn(move || {
            render_loop_with_clock(
                FixedPresenter(SurfaceFrameStatus::Submitted),
                &loop_mailbox,
                &redraw_tx,
                &loop_retry,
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
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::from_parts_for_test(
                SurfaceFrameStatus::Submitted,
                stamps,
            )),
            &mailbox,
            &redraw_tx,
            &AtomicBool::new(false),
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
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        render_loop_with_clock(
            FixedOutcomePresenter(outcome),
            &mailbox,
            &redraw_tx,
            &AtomicBool::new(false),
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
            SurfaceFrameOutcome::skipped(SkipReason::Transient),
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
            SurfaceFrameOutcome::skipped_with(SkipReason::Occluded, stamps),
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
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        render_loop_with_clock(
            FixedOutcomePresenter(SurfaceFrameOutcome::from_parts_for_test(
                SurfaceFrameStatus::Submitted,
                stamps,
            )),
            &mailbox,
            &redraw_tx,
            &AtomicBool::new(false),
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
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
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
                &redraw_tx,
                &AtomicBool::new(false),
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
            dequeued_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("wait_for_snapshot drains the slot before it checks for shutdown"),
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
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        render_loop_with_clock(
            FixedPresenter(SurfaceFrameStatus::Submitted),
            &mailbox,
            &redraw_tx,
            &AtomicBool::new(false),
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
        let (redraw_tx, _redraw_rx) = mpsc::channel(1);
        render_loop_with_clock(
            GpuReportingPresenter {
                pending: Vec::new(),
            },
            &mailbox,
            &redraw_tx,
            &AtomicBool::new(false),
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
}
