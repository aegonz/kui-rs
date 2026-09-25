//! Testing harness for a window's frame loop (KUI v2 V1 T0; `testing`).
//!
//! [`LoopHarness`] runs a real `WindowTask` (its `FrameStep`, `WakeSlot`,
//! `FrameScheduler` and event channel) with no winit window and no GPU. A
//! null host takes the winit calls, and a counting presenter stands in for
//! the compositor on a real render thread. The caller supplies the clock, the
//! wake slot and the link, so a test can script both (`ManualClock` and its
//! own `LinkControl`) or use the process link thread.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::link_thread::LinkControl;
use kui_frame::{Clock, FrameKind, LinkSink, LinkTick};
use parking_lot::{Condvar, Mutex};
use tokio_util::sync::CancellationToken;
use winit::window::{CursorGrabMode, CursorIcon};

use crate::event::{
    ControlChannelsTx, WindowEvent, WindowEventTx, create_control_channels, create_window_channel,
};
use crate::graphics::{SurfaceFrameOutcome, SurfaceFrameStatus};
use crate::layout::Size;
use crate::render::FrameSnapshot;
use crate::view_host::{ViewContainer, ViewFactory};
use crate::window::{LatencyProfile, WindowId, WindowSessionId};

use super::frame_step::WindowHost;
use super::render_thread::{PresentFrame, RenderThread, RenderTimings};
use super::wake::WakeSlot;
use super::window_task::{WindowTask, WindowTaskParts};

/// One step the loop produced (published or clean).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProducedFrame {
    /// The scheduler slot.
    pub slot: u64,
    /// The scheduler's frame kind.
    pub kind: FrameKind,
    /// The loop's clock sample for the step.
    pub at: Instant,
    /// `false` for a clean step.
    pub published: bool,
}

/// A frame the counting presenter received.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresentedFrame {
    /// The snapshot's frame id.
    pub frame_id: u64,
    /// The snapshot's logical viewport.
    pub viewport: Size,
}

/// What the loop has reported so far.
#[derive(Clone, Debug, Default)]
pub struct ProbeState {
    /// Loop iterations started.
    pub iterations: u64,
    /// Times the loop entered its wait.
    pub parks: u64,
    /// Parks with demand pending, no deadline armed and the link stopped:
    /// the HOST-15 shape. Must stay 0.
    pub parks_with_pending_unarmed: u64,
    /// Window events processed (before coalescing).
    pub events_processed: u64,
    /// Wakes that carried a link tick.
    pub link_ticks: u64,
    /// Wakes that carried an armed deadline.
    pub deadlines: u64,
    /// Whether the loop is in its wait now.
    pub parked: bool,
    /// Every step, in order.
    pub frames: Vec<ProducedFrame>,
}

/// The loop's report channel to a test.
#[derive(Default)]
pub struct LoopProbe {
    state: Mutex<ProbeState>,
    changed: Condvar,
}

impl LoopProbe {
    pub(crate) fn iteration(&self) {
        let mut state = self.state.lock();
        state.iterations += 1;
        state.parked = false;
    }

    pub(crate) fn events(&self, count: u64) {
        self.state.lock().events_processed += count;
    }

    pub(crate) fn wake(&self, link: bool, deadline: bool) {
        let mut state = self.state.lock();
        state.link_ticks += u64::from(link);
        state.deadlines += u64::from(deadline);
    }

    pub(crate) fn produced(&self, frame: ProducedFrame) {
        self.state.lock().frames.push(frame);
        self.changed.notify_all();
    }

    pub(crate) fn park(&self, pending_unarmed: bool) {
        let mut state = self.state.lock();
        state.parks += 1;
        state.parks_with_pending_unarmed += u64::from(pending_unarmed);
        state.parked = true;
        drop(state);
        self.changed.notify_all();
    }

    /// A copy of the report.
    pub fn snapshot(&self) -> ProbeState {
        self.state.lock().clone()
    }

    /// Wait until `done` holds, up to `timeout`.
    pub fn wait_until(
        &self,
        timeout: Duration,
        done: impl Fn(&ProbeState) -> bool,
    ) -> Option<ProbeState> {
        let end = Instant::now() + timeout;
        let mut state = self.state.lock();
        loop {
            if done(&state) {
                return Some(state.clone());
            }
            let now = Instant::now();
            if now >= end {
                return None;
            }
            self.changed.wait_for(&mut state, end - now);
        }
    }
}

/// How to build a [`LoopHarness`].
pub struct LoopHarnessConfig {
    /// The loop's clock.
    pub clock: Arc<dyn Clock>,
    /// The window's wake slot; the link's sink.
    pub wake: Arc<WakeSlot>,
    /// The window's link.
    pub link: Box<dyn LinkControl>,
    /// The refresh period the scheduler starts with.
    pub period: Duration,
    /// The window's logical size.
    pub size: Size,
    /// Injected delay between the loop's decision and its wait (H08).
    pub park_delay: Duration,
}

/// What the test sent, named as the probe counts it.
#[derive(Clone, Copy, Default)]
struct Sent {
    events_processed: u64,
    link_ticks: u64,
    deadlines: u64,
}

/// A running window frame loop with a null host and a counting presenter.
pub struct LoopHarness {
    runtime: tokio::runtime::Runtime,
    events: WindowEventTx,
    wake: Arc<WakeSlot>,
    probe: Arc<LoopProbe>,
    presented: Arc<Mutex<Vec<PresentedFrame>>>,
    shutdown: CancellationToken,
    join: Option<tokio::task::JoinHandle<()>>,
    _control: ControlChannelsTx,
    sent: Sent,
}

impl LoopHarness {
    /// Build the window task for `view` and spawn its loop on a two-worker
    /// multi-thread runtime, as production does.
    pub fn start(config: LoopHarnessConfig, view: ViewFactory) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("loop harness runtime");
        let container =
            ViewContainer::new(view, runtime.handle().clone(), Arc::clone(&config.wake));
        let (events, event_rx) = create_window_channel();
        let (control, _control_rx) = create_control_channels();
        let presented = Arc::new(Mutex::new(Vec::new()));
        let id = WindowId::next();
        let session_id = WindowSessionId::next();
        #[cfg(feature = "metrics")]
        let timings = Arc::new(crate::metrics::WindowTimings::new(
            session_id,
            config.period,
            crate::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY,
        ));
        #[cfg(feature = "metrics")]
        let render_timings = RenderTimings::observing(Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let render_timings = RenderTimings::default();
        let render_thread = RenderThread::spawn_with(
            CountingPresenter {
                presented: Arc::clone(&presented),
            },
            id,
            Arc::clone(&config.wake),
            render_timings,
        );
        let probe = Arc::new(LoopProbe::default());
        let mut task = WindowTask::from_parts(WindowTaskParts {
            id,
            session_id,
            host: Arc::new(NullHost),
            render_thread,
            available_present_modes: vec![wgpu::PresentMode::Fifo],
            container,
            event_rx,
            wake: Arc::clone(&config.wake),
            link: config.link,
            clock: config.clock,
            period: config.period,
            command_tx: control.command_tx.clone(),
            size: config.size,
            latency_profile: LatencyProfile::default(),
            #[cfg(feature = "metrics")]
            timings,
        });
        task.attach_probe(Arc::clone(&probe), config.park_delay);
        let shutdown = CancellationToken::new();
        let join = runtime.spawn(Box::pin(task.run(shutdown.clone())));
        Self {
            runtime,
            events,
            wake: config.wake,
            probe,
            presented,
            shutdown,
            join: Some(join),
            _control: control,
            sent: Sent::default(),
        }
    }

    /// Send a window event.
    pub fn send(&mut self, event: WindowEvent) {
        self.events.send(event).expect("window event channel open");
        self.sent.events_processed += 1;
    }

    /// Deliver a link tick, as the link thread would.
    pub fn tick(&mut self, tick: LinkTick) {
        self.wake.tick(tick);
        self.sent.link_ticks += 1;
    }

    /// Fire an armed deadline, as the link thread would.
    pub fn fire_deadline(&mut self, at: Instant) {
        self.wake.deadline(at);
        self.sent.deadlines += 1;
    }

    /// Wait until the loop has handled everything sent and parked. Panics
    /// after `timeout`.
    pub fn settle(&self, timeout: Duration) -> ProbeState {
        let sent = self.sent;
        self.probe
            .wait_until(timeout, |state| {
                state.parked
                    && state.events_processed == sent.events_processed
                    && state.link_ticks == sent.link_ticks
                    && state.deadlines == sent.deadlines
            })
            .unwrap_or_else(|| {
                panic!(
                    "frame loop did not settle within {timeout:?}: {:?}",
                    self.probe.snapshot()
                )
            })
    }

    /// Wait until the loop has produced `count` steps. Panics after `timeout`.
    pub fn wait_for_frames(&self, count: usize, timeout: Duration) -> ProbeState {
        self.probe
            .wait_until(timeout, |state| state.frames.len() >= count)
            .unwrap_or_else(|| panic!("fewer than {count} frames within {timeout:?}"))
    }

    /// A copy of the loop's report.
    pub fn probe(&self) -> ProbeState {
        self.probe.snapshot()
    }

    /// Frames the presenter received once `done` holds, polled up to
    /// `timeout` (the render thread is asynchronous).
    pub fn presented_until(
        &self,
        timeout: Duration,
        done: impl Fn(&[PresentedFrame]) -> bool,
    ) -> Vec<PresentedFrame> {
        let end = Instant::now() + timeout;
        loop {
            let frames = self.presented.lock().clone();
            if done(&frames) || Instant::now() >= end {
                return frames;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Stop the loop and join it (the render thread joins inside).
    pub fn shutdown(mut self) {
        self.shutdown.cancel();
        if let Some(join) = self.join.take() {
            self.runtime.block_on(join).expect("window task");
        }
    }
}

impl Drop for LoopHarness {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

struct NullHost;

impl WindowHost for NullHost {
    fn set_cursor(&self, _icon: CursorIcon) {}

    fn set_cursor_visible(&self, _visible: bool) {}

    fn set_ime_allowed(&self, _allowed: bool) {}

    fn set_cursor_grab(&self, _mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
        Ok(())
    }

    fn request_redraw(&self) {}
}

struct CountingPresenter {
    presented: Arc<Mutex<Vec<PresentedFrame>>>,
}

impl PresentFrame for CountingPresenter {
    fn present_frame(&mut self, snapshot: &mut FrameSnapshot) -> SurfaceFrameOutcome {
        self.presented.lock().push(PresentedFrame {
            frame_id: snapshot.frame_id,
            viewport: snapshot.viewport,
        });
        SurfaceFrameOutcome::for_test(SurfaceFrameStatus::Submitted)
    }
}
