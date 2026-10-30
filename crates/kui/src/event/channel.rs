//! Channel infrastructure for thread communication.
//!
//! This module provides the channel types that enable bidirectional
//! communication between the main winit thread and the async tokio runtime.
//!
//! # Architecture: Control Plane + Data Plane
//!
//! We separate communication into two layers:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                            CONTROL PLANE                                │
//! │         App-level lifecycle events (window created/closed, exit)        │
//! │                                                                         │
//! │   Main Thread ─── AppControlEvent ───► Async Runtime                    │
//! │   Main Thread ◄─── AppCommand ─────── Async Runtime                     │
//! └─────────────────────────────────────────────────────────────────────────┘
//!
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                             DATA PLANE                                  │
//! │              Per-window input events (mouse, keyboard, resize)          │
//! │                                                                         │
//! │   ┌─────────┐      ┌─────────┐      ┌─────────┐                        │
//! │   │Window 1 │      │Window 2 │      │Window 3 │                        │
//! │   └────┬────┘      └────┬────┘      └────┬────┘                        │
//! │        │                │                │                              │
//! │        ▼                ▼                ▼                              │
//! │   ┌─────────┐      ┌─────────┐      ┌─────────┐                        │
//! │   │Channel 1│      │Channel 2│      │Channel 3│  (parallel processing) │
//! │   └────┬────┘      └────┬────┘      └────┬────┘                        │
//! │        │                │                │                              │
//! │        ▼                ▼                ▼                              │
//! │   ┌─────────┐      ┌─────────┐      ┌─────────┐                        │
//! │   │ Task 1  │      │ Task 2  │      │ Task 3  │   Async Runtime        │
//! │   └─────────┘      └─────────┘      └─────────┘                        │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Why Per-Window Channels?
//!
//! - **Parallel processing**: Each window's events processed independently
//! - **No head-of-line blocking**: Busy window doesn't block others
//! - **Natural isolation**: Window tasks can have independent state
//! - **Clean shutdown**: Closing window channel terminates its task
//!
//! # Why Bounded Channels?
//!
//! The winit thread must never block, but unbounded channels can hide a
//! runaway producer until memory pressure becomes the failure mode. KUI uses
//! small bounded queues with non-blocking sends instead:
//!
//! - **Never blocks**: all sends are immediate `try_send`-style operations
//! - **Bounded memory**: control, command, and per-window queues have caps
//! - **Coalescing pressure valve**: replaceable window events can evict older
//!   replaceable events so discrete input is preserved whenever possible
//! - **Metrics**: dropped events and maximum queue depth are recorded
//!
//! Per-window tasks drain with a frame budget and coalesce replaceable bursts
//! (pointer movement, resize, redraw) before presentation so transient input
//! floods do not starve rendering.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};

use tokio::sync::Notify;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};

use accesskit::ActionRequest;

use super::AppCommand;
use super::wake_queue::{HostReceiver, HostSender, HostWaker, host_channel};
use crate::component::{InputEvent, PointerGestureEvent, PointerSignalEvent};
use crate::environment::SystemColorScheme;
use crate::layout::Size;
use crate::metrics::metrics;
use crate::window::WindowSessionId;

/// Main-thread to runtime control queue capacity.
pub const CONTROL_CHANNEL_CAPACITY: usize = 256;
/// Runtime to main-thread command queue capacity.
pub const COMMAND_CHANNEL_CAPACITY: usize = 256;
/// Per-window event queue capacity.
pub const WINDOW_EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Current logical window size plus the display scale used for physical output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    /// Window size in KUI logical pixels.
    pub logical_size: Size,
    /// Window scale factor used to convert logical pixels to physical pixels.
    pub scale_factor: f64,
}

impl WindowGeometry {
    /// Build geometry from logical pixel dimensions and display scale.
    #[inline]
    pub fn from_logical_pixels(width: u32, height: u32, scale_factor: f64) -> Self {
        Self::new(Size::new(width as f32, height as f32), scale_factor)
    }

    /// Build geometry from logical size and display scale.
    #[inline]
    pub fn new(logical_size: Size, scale_factor: f64) -> Self {
        Self {
            logical_size: sanitize_logical_size(logical_size),
            scale_factor: sanitize_scale_factor(scale_factor),
        }
    }

    /// Return this geometry with a different display scale.
    #[inline]
    pub fn with_scale_factor(self, scale_factor: f64) -> Self {
        Self::new(self.logical_size, scale_factor)
    }

    /// Logical width rounded to a positive integer.
    #[inline]
    pub fn logical_width(self) -> u32 {
        positive_rounded_u32(f64::from(self.logical_size.width))
    }

    /// Logical height rounded to a positive integer.
    #[inline]
    pub fn logical_height(self) -> u32 {
        positive_rounded_u32(f64::from(self.logical_size.height))
    }

    /// Physical backing size rounded from logical size and scale factor.
    #[inline]
    pub fn physical_size(self) -> (u32, u32) {
        (
            positive_rounded_u32(f64::from(self.logical_size.width) * self.scale_factor),
            positive_rounded_u32(f64::from(self.logical_size.height) * self.scale_factor),
        )
    }
}

fn sanitize_logical_size(size: Size) -> Size {
    Size::new(
        sanitize_positive_f32(size.width),
        sanitize_positive_f32(size.height),
    )
}

fn sanitize_positive_f32(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

fn sanitize_scale_factor(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

fn positive_rounded_u32(value: f64) -> u32 {
    if value.is_finite() {
        value.round().max(1.0) as u32
    } else {
        1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueCoalesceKey {
    PointerMove,
    SurfaceSize,
    Redraw,
    /// Animation frame-interval hint derived from the window's
    /// current monitor refresh rate. Coalesces because only the most
    /// recent monitor wins; intermediate values are stale.
    FrameInterval,
    /// Display capability snapshot — only the newest matters; rapid drags
    /// across multiple monitors collapse to the final state.
    DisplayCaps,
}

/// Wakes a receiver that polls with `try_recv` instead of awaiting: the
/// window channel's UI thread. Called after every admitted send and when
/// the last sender drops.
pub(crate) trait QueueWaker: Send + Sync + 'static {
    /// Wake the receiver.
    fn wake(&self);
}

struct BoundedQueueInner<T> {
    queue: std::sync::Mutex<VecDeque<T>>,
    notify: Notify,
    sender_count: AtomicUsize,
    receiver_alive: AtomicBool,
    capacity: usize,
    coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
    /// Woken with `notify` (the window channel's `WakeSlot`).
    waker: Option<Arc<dyn QueueWaker>>,
}

impl<T> BoundedQueueInner<T> {
    fn new(
        capacity: usize,
        coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
        waker: Option<Arc<dyn QueueWaker>>,
    ) -> Self {
        assert!(capacity > 0, "bounded queue capacity must be non-zero");
        Self {
            queue: std::sync::Mutex::new(VecDeque::with_capacity(capacity)),
            notify: Notify::new(),
            sender_count: AtomicUsize::new(1),
            receiver_alive: AtomicBool::new(true),
            capacity,
            coalesce_key,
            waker,
        }
    }
}

/// Non-blocking sender for a bounded KUI event queue.
pub struct BoundedEventSender<T> {
    inner: Arc<BoundedQueueInner<T>>,
}

impl<T> std::fmt::Debug for BoundedEventSender<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedEventSender")
            .field("capacity", &self.inner.capacity)
            .field("queue_depth", &self.len())
            .finish_non_exhaustive()
    }
}

impl<T> Clone for BoundedEventSender<T> {
    fn clone(&self) -> Self {
        self.inner.sender_count.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T> Drop for BoundedEventSender<T> {
    fn drop(&mut self) {
        if self.inner.sender_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            // `notify_one`, not `notify_waiters`: the latter only wakes
            // already-registered waiters and stores nothing, so a receiver
            // whose `Notified` future does not exist yet would sleep
            // forever. `notify_one` stores a permit that the next waiter
            // consumes — the disconnect wakeup can never be lost. Only one
            // receiver exists per channel, so one permit suffices.
            self.inner.notify.notify_one();
            if let Some(waker) = &self.inner.waker {
                waker.wake();
            }
        }
    }
}

impl<T> BoundedEventSender<T> {
    /// Try to enqueue an event without blocking the caller.
    ///
    /// If the queue is full, the sender first evicts an older replaceable event
    /// when that preserves discrete input ordering. If no safe eviction exists,
    /// the event is returned as [`TrySendError::Full`].
    pub fn send(&self, event: T) -> Result<(), TrySendError<T>> {
        if !self.inner.receiver_alive.load(Ordering::Acquire) {
            return Err(TrySendError::Closed(event));
        }

        let mut event = Some(event);
        let result = {
            let mut queue = self
                .inner
                .queue
                .lock()
                .expect("bounded event queue mutex poisoned");

            // The receiver's drop closes and empties the queue under this
            // lock, so the check here orders admission against it: an event
            // lands before the drop, which then drops it, or is refused.
            // None is left queued after it.
            if !self.inner.receiver_alive.load(Ordering::Acquire) {
                return Err(TrySendError::Closed(
                    event.take().expect("event should still be available"),
                ));
            }

            if queue.len() < self.inner.capacity {
                queue.push_back(event.take().expect("event should still be available"));
                Ok(queue.len())
            } else if let Some(eviction_index) = eviction_index(
                &queue,
                event.as_ref().expect("event should still be available"),
                self.inner.coalesce_key,
            ) {
                queue.remove(eviction_index);
                queue.push_back(event.take().expect("event should still be available"));
                metrics().inc_event_dropped();
                Ok(queue.len())
            } else {
                metrics().inc_event_dropped();
                Err(TrySendError::Full(
                    event.take().expect("event should still be available"),
                ))
            }
        };

        match result {
            Ok(depth) => {
                metrics().record_event_queue_depth(depth as u64);
                self.inner.notify.notify_one();
                if let Some(waker) = &self.inner.waker {
                    waker.wake();
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Alias for [`send`](Self::send) to make the non-blocking behavior explicit.
    pub fn try_send(&self, event: T) -> Result<(), TrySendError<T>> {
        self.send(event)
    }

    /// Return the number of currently queued events.
    pub fn len(&self) -> usize {
        self.inner
            .queue
            .lock()
            .expect("bounded event queue mutex poisoned")
            .len()
    }

    /// Return true when there are no queued events.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Return true if the receiver has been dropped.
    pub fn is_closed(&self) -> bool {
        !self.inner.receiver_alive.load(Ordering::Acquire)
    }
}

/// Receiver for a bounded KUI event queue.
pub struct BoundedEventReceiver<T> {
    inner: Arc<BoundedQueueInner<T>>,
}

impl<T> std::fmt::Debug for BoundedEventReceiver<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedEventReceiver")
            .field("capacity", &self.inner.capacity)
            .field("queue_depth", &self.len())
            .finish_non_exhaustive()
    }
}

impl<T> Drop for BoundedEventReceiver<T> {
    /// Close the queue and drop every event it still holds.
    ///
    /// Nothing drains a queue after its receiver, but its senders keep it
    /// alive. An event left in it would keep whatever it owns, such as a
    /// command's reply sender, whose caller would then wait for a reply
    /// that never comes. The events are dropped after the lock is released:
    /// an event's drop runs code this queue does not control, such as
    /// waking the caller that awaits its reply.
    fn drop(&mut self) {
        let queued = {
            let mut queue = self
                .inner
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.inner.receiver_alive.store(false, Ordering::Release);
            std::mem::take(&mut *queue)
        };
        self.inner.notify.notify_waiters();
        drop(queued);
    }
}

impl<T> BoundedEventReceiver<T> {
    /// Receive the next queued event, waiting asynchronously if needed.
    ///
    /// Returns `None` after all senders have been dropped and queued events
    /// have been drained.
    pub async fn recv(&mut self) -> Option<T> {
        // Local handle so the `Notified` future borrows the queue state
        // rather than `self` (which `try_recv` needs mutably).
        let inner = Arc::clone(&self.inner);
        loop {
            // Create the wakeup future BEFORE checking the queue. A `send`
            // or last-sender drop landing between the check and the await
            // is then guaranteed to wake this future (tokio delivers
            // notifications to `Notified` futures from the moment they are
            // created); creating it after the check would lose that wakeup
            // and sleep forever on the window-close path.
            let notified = inner.notify.notified();
            tokio::pin!(notified);
            match self.try_recv() {
                Ok(event) => return Some(event),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => notified.as_mut().await,
            }
        }
    }

    /// Try to receive one event without waiting.
    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        let mut queue = self
            .inner
            .queue
            .lock()
            .expect("bounded event queue mutex poisoned");
        if let Some(event) = queue.pop_front() {
            metrics().record_event_queue_depth(queue.len() as u64);
            return Ok(event);
        }
        if self.inner.sender_count.load(Ordering::Acquire) == 0 {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    /// Return the number of currently queued events.
    pub fn len(&self) -> usize {
        self.inner
            .queue
            .lock()
            .expect("bounded event queue mutex poisoned")
            .len()
    }

    /// Return true when there are no queued events.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether every sender has dropped. Events may still be queued.
    pub(crate) fn is_disconnected(&self) -> bool {
        self.inner.sender_count.load(Ordering::Acquire) == 0
    }
}

fn bounded_event_channel<T>(
    capacity: usize,
    coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
) -> (BoundedEventSender<T>, BoundedEventReceiver<T>) {
    waking_channel(capacity, coalesce_key, None)
}

/// [`bounded_event_channel`] whose admitted sends and last-sender drop also
/// call `waker`.
fn waking_channel<T>(
    capacity: usize,
    coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
    waker: Option<Arc<dyn QueueWaker>>,
) -> (BoundedEventSender<T>, BoundedEventReceiver<T>) {
    let inner = Arc::new(BoundedQueueInner::new(capacity, coalesce_key, waker));
    (
        BoundedEventSender {
            inner: inner.clone(),
        },
        BoundedEventReceiver { inner },
    )
}

fn no_coalescing<T>(_event: &T) -> Option<QueueCoalesceKey> {
    None
}

/// A bounded queue with no coalescing (the host command queue).
pub(crate) fn plain_channel<T>(
    capacity: usize,
) -> (BoundedEventSender<T>, BoundedEventReceiver<T>) {
    bounded_event_channel(capacity, no_coalescing)
}

fn eviction_index<T>(
    queue: &VecDeque<T>,
    event: &T,
    coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
) -> Option<usize> {
    let key = coalesce_key(event);

    if let Some(key) = key
        && let Some(index) = queue
            .iter()
            .position(|queued| coalesce_key(queued) == Some(key))
    {
        return Some(index);
    }

    if key.is_none() {
        return queue
            .iter()
            .position(|queued| coalesce_key(queued).is_some());
    }

    None
}

// ============================================================================
// Control Plane: App-level communication
// ============================================================================

/// Control events sent from main thread to async runtime.
///
/// These are app-level lifecycle events, not per-window input events.
/// In the fire-and-forget architecture, the main thread starts each window's
/// UI thread directly, so these events are primarily informational.
#[derive(Debug)]
pub(crate) enum AppControlEvent {
    /// A new window was created.
    ///
    /// This is informational - the main thread starts the window's UI
    /// thread directly. This event allows the control task to track window
    /// lifecycle for logging and coordination.
    WindowCreated {
        /// The session's stable identifier. Carried for protocol
        /// completeness; the control task no longer reads it since the
        /// window-lifecycle log was removed.
        #[allow(dead_code)]
        session_id: WindowSessionId,
    },

    /// A window was closed.
    ///
    /// The window's event channel has been closed, so the window's loop
    /// will naturally terminate. This event is informational.
    WindowClosed {
        /// The session that was closed. Carried for protocol completeness;
        /// the control task no longer reads it since the window-lifecycle
        /// log was removed.
        #[allow(dead_code)]
        session_id: WindowSessionId,
    },

    /// The application is exiting.
    ///
    /// All windows are closing. The async runtime should clean up
    /// and terminate.
    Exiting,
}

/// Creates the control plane channels; command sends wake the host through `waker`.
///
/// Returns the main thread and async runtime halves of the control channels.
pub(crate) fn create_control_channels(
    waker: Arc<dyn HostWaker>,
) -> (ControlChannelsTx, ControlChannelsRx) {
    let (control_tx, control_rx) = bounded_event_channel(CONTROL_CHANNEL_CAPACITY, no_coalescing);
    let (command_tx, command_rx) = host_channel(COMMAND_CHANNEL_CAPACITY, waker);

    let tx = ControlChannelsTx {
        control_tx,
        command_tx: command_tx.clone(),
        command_rx,
    };
    let rx = ControlChannelsRx { control_rx };
    (tx, rx)
}

/// Control plane channels for the main winit thread.
///
/// Used to send app-level events and receive commands.
pub(crate) struct ControlChannelsTx {
    /// Sender for control events (window created, closed, exiting).
    pub control_tx: AppControlEventTx,

    /// Sender for commands to the main thread.
    ///
    /// This is cloned into per-window tasks for main-thread work such as
    /// applying accessibility tree updates.
    pub command_tx: AppCommandTx,

    /// Receiver for commands from async runtime.
    pub command_rx: AppCommandRx,
}

/// Control plane channels for the async runtime.
///
/// Used to receive app-level events and send commands.
pub(crate) struct ControlChannelsRx {
    /// Receiver for control events.
    pub control_rx: AppControlEventRx,
}

/// Sender half for app-level control events.
pub(crate) type AppControlEventTx = BoundedEventSender<AppControlEvent>;
/// Receiver half for app-level control events.
pub(crate) type AppControlEventRx = BoundedEventReceiver<AppControlEvent>;
/// Sender half for app commands; every send wakes the winit host (H01).
pub(crate) type AppCommandTx = HostSender<AppCommand>;
/// Receiver half for app commands (drained by the winit host).
pub(crate) type AppCommandRx = HostReceiver<AppCommand>;

// ============================================================================
// Data Plane: Per-window communication
// ============================================================================

/// Host-observed phase of the operating system's momentum continuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerMomentumPhase {
    /// First sample of the OS-owned tail.
    Start,
    /// Subsequent tail sample.
    Update,
    /// Normal terminal sample.
    End,
    /// Cancelled terminal sample.
    Cancel,
}

/// Phase metadata plus the unchanged component-facing pointer signal.
#[derive(Debug, Clone)]
pub struct PointerMomentumEvent {
    /// Signal delivered through the existing pointer-signal consumer seam.
    pub signal: PointerSignalEvent,
    /// Host-only continuation phase.
    pub phase: PointerMomentumPhase,
}

/// Stable generation assigned to one direct-wheel plus OS-momentum sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WheelSequenceId(pub u64);

/// Host provenance carried until the container unwraps the existing event.
#[derive(Debug, Clone)]
pub enum WheelSequenceKind {
    /// Direct finger transaction.
    Direct(PointerGestureEvent),
    /// OS-owned continuation delivered as a pointer signal.
    Momentum(PointerMomentumEvent),
}

/// Ordered host envelope for a phase-shaped pixel-wheel transaction.
#[derive(Debug, Clone)]
pub struct WheelSequenceEvent {
    /// Stable direct-plus-tail generation.
    pub id: WheelSequenceId,
    /// Direct gesture or momentum-signal payload.
    pub kind: WheelSequenceKind,
}

impl WheelSequenceEvent {
    /// Timestamp of the wrapped direct-gesture or momentum-signal payload:
    /// the wheel event's OS time, or its receive time when the host had none
    /// it could trust.
    #[inline]
    pub fn timestamp(&self) -> crate::component::EventTimestamp {
        match &self.kind {
            WheelSequenceKind::Direct(gesture) => gesture.timestamp(),
            WheelSequenceKind::Momentum(momentum) => momentum.signal.timestamp(),
        }
    }
}

/// Maximum timestamp gap accepted by both producer and container handoff.
pub(crate) const MOMENTUM_PHASE_HANDOFF_WINDOW: std::time::Duration =
    std::time::Duration::from_millis(50);

/// Events for a specific window.
///
/// These events don't include a `WindowId` because they're sent on a
/// per-window channel - the receiver already knows which window it handles.
///
/// # Event Types
///
/// | Variant | Description | Frequency |
/// |---------|-------------|-----------|
/// | `Resized` | Window size changed | Low |
/// | `ScaleFactorChanged` | Window scale factor changed | Low |
/// | `RedrawRequested` | Window needs redraw | Low |
/// | `Input` | Positional, button, keyboard, IME, and lifecycle input | High |
/// | `PointerSignal` | Stateless wheel / precision-scroll sample | High |
/// | `PointerGesture` | Stateful pan/zoom lifecycle | High |
/// | `WheelSequence` | Ordered host wheel provenance and OS momentum | High |
#[derive(Debug, Clone)]
pub enum WindowEvent {
    /// The window was resized.
    ///
    /// The window task should resize the surface and re-render.
    Resized {
        /// New logical window size plus the current display scale.
        geometry: WindowGeometry,
    },

    /// The window's scale factor changed (HiDPI changes).
    ///
    /// The window task should update scale-dependent rendering and resize
    /// the surface to the new physical size.
    ScaleFactorChanged {
        /// Preserved logical window size plus the new display scale.
        geometry: WindowGeometry,
    },

    /// The window needs to be redrawn.
    ///
    /// Sent when the OS requests a redraw (e.g., window uncovered).
    RedrawRequested,

    /// The OS reported a change in window visibility.
    ///
    /// `occluded == true` means the window is fully covered by other
    /// windows / off-screen / minimized — the OS will not present any
    /// frames we submit. The window task suspends rendering while
    /// occluded so the loop doesn't spin on `surface.get_current_texture`
    /// returning `Outdated` / `Occluded` and self-re-requesting a
    /// redraw every iteration. `occluded == false` means visibility has
    /// returned; the task resumes the normal render path.
    Occluded {
        /// `true` when the window has just been occluded; `false` when
        /// it has just become visible again.
        occluded: bool,
    },

    /// The operating-system light/dark theme changed for this window.
    ThemeChanged {
        /// New resolved system color scheme.
        scheme: SystemColorScheme,
    },

    /// Component-level input event.
    ///
    /// This wraps all input types (mouse, keyboard, etc.) in a unified
    /// format suitable for the component system.
    Input(InputEvent),

    /// Stateless pointer-signal sample (wheel / precision scroll).
    PointerSignal(PointerSignalEvent),

    /// Stateful pointer-gesture event (trackpad pan/zoom lifecycle).
    PointerGesture(PointerGestureEvent),

    /// Host-only direct-wheel/OS-momentum provenance envelope.
    ///
    /// Component handlers still receive the existing gesture or signal
    /// payload. Exhaustive host matches must dispatch this variant through
    /// `ViewContainer::handle_wheel_sequence_input`.
    WheelSequence(WheelSequenceEvent),

    /// AccessKit requested an action for an accessibility node in this window.
    AccessibilityAction(ActionRequest),

    /// The refresh period derived from the window's monitor has changed.
    ///
    /// Sent when the window moves between monitors with different refresh
    /// rates, or when the scale factor change implies a new
    /// `current_monitor`. The window task hands the new period to its frame
    /// scheduler (`kui_frame::SchedulerEvent::Period`) and its link, so the
    /// slot grid follows the display (KUI v2 V1).
    FrameIntervalChanged {
        /// The new per-frame interval (e.g. `Duration::from_millis(16)`
        /// for 60 Hz, `Duration::from_micros(8_333)` for 120 Hz).
        interval: std::time::Duration,
    },

    /// The display backing this window changed capabilities (typically
    /// because the window crossed onto a different monitor with a different
    /// max refresh rate).
    ///
    /// Carries the boolean gate signal — `true` when the new monitor is
    /// high-refresh-capable. The window task uses this to decide whether
    /// to call `WindowSurface::reconfigure_present_mode`.
    DisplayCapsChanged {
        /// `true` when the new monitor's hardware claims a refresh rate
        /// above 60 Hz (ProMotion / VRR). `false` for conventional 60 Hz
        /// displays where Immediate could tear.
        safe_for_immediate: bool,
    },

    /// The OS Low Power Mode or Reduce Motion setting changed (V1-D17).
    ///
    /// The window task folds it into its `ActivityState`. Unchanged flags do
    /// nothing; a change asks the scheduler for one produce attempt (clean
    /// unless a registration fires or marks), so the new policy takes effect.
    OsActivityChanged {
        /// Low Power Mode is on.
        low_power: bool,
        /// Reduce Motion is on.
        reduce_motion: bool,
    },
}

/// Sender half of a per-window event channel.
///
/// Stored in `WindowEntry` on the main thread. Sending is non-blocking and
/// bounded, and an admitted send wakes the window's UI thread.
pub type WindowEventTx = BoundedEventSender<WindowEvent>;

/// Receiver half of a per-window event channel, drained with `try_recv` on
/// the window's UI thread.
pub type WindowEventRx = BoundedEventReceiver<WindowEvent>;

/// Creates a bounded per-window event channel whose admitted sends, and the
/// drop of its last sender, wake `waker` (the window's `WakeSlot`, which
/// signals `EVENT`).
pub(crate) fn create_window_channel(waker: Arc<dyn QueueWaker>) -> (WindowEventTx, WindowEventRx) {
    waking_channel(
        WINDOW_EVENT_CHANNEL_CAPACITY,
        window_event_coalesce_key,
        Some(waker),
    )
}

fn window_event_coalesce_key(event: &WindowEvent) -> Option<QueueCoalesceKey> {
    match event {
        WindowEvent::Resized { .. } | WindowEvent::ScaleFactorChanged { .. } => {
            Some(QueueCoalesceKey::SurfaceSize)
        }
        WindowEvent::RedrawRequested => Some(QueueCoalesceKey::Redraw),
        WindowEvent::Input(InputEvent::MouseMoved { .. }) => Some(QueueCoalesceKey::PointerMove),
        WindowEvent::FrameIntervalChanged { .. } => Some(QueueCoalesceKey::FrameInterval),
        WindowEvent::DisplayCapsChanged { .. } => Some(QueueCoalesceKey::DisplayCaps),
        WindowEvent::Input(_)
        | WindowEvent::PointerSignal(_)
        | WindowEvent::PointerGesture(_)
        | WindowEvent::WheelSequence(_)
        | WindowEvent::Occluded { .. }
        | WindowEvent::ThemeChanged { .. }
        | WindowEvent::AccessibilityAction(_)
        | WindowEvent::OsActivityChanged { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::component::{EventTimestamp, PointerGestureEvent, PointerSignalEvent};
    use crate::input::{Key, KeyboardEvent, Modifiers, PhysicalKey, ScrollDelta};

    use super::*;

    fn mouse_move(x: f32) -> WindowEvent {
        WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        })
    }

    fn key_press(key: char) -> WindowEvent {
        WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Character(key),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::empty(),
                repeat: false,
                text: Some(key.to_string()),
            },
            timestamp: EventTimestamp::now(),
        })
    }

    fn direct_end(id: WheelSequenceId) -> WindowEvent {
        WindowEvent::WheelSequence(WheelSequenceEvent {
            id,
            kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd {
                x: 10.0,
                y: 20.0,
                timestamp: EventTimestamp::now(),
            }),
        })
    }

    fn momentum(id: WheelSequenceId, phase: PointerMomentumPhase) -> WindowEvent {
        WindowEvent::WheelSequence(WheelSequenceEvent {
            id,
            kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                signal: PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
                    x: 10.0,
                    y: 20.0,
                    timestamp: EventTimestamp::now(),
                },
                phase,
            }),
        })
    }

    #[test]
    fn window_geometry_converts_logical_size_to_physical_density() {
        let geometry = WindowGeometry::from_logical_pixels(800, 600, 2.0);

        assert_eq!(geometry.logical_size, Size::new(800.0, 600.0));
        assert_eq!(geometry.logical_width(), 800);
        assert_eq!(geometry.logical_height(), 600);
        assert_eq!(geometry.physical_size(), (1600, 1200));
    }

    #[test]
    fn window_geometry_sanitizes_invalid_values() {
        let geometry = WindowGeometry::new(Size::new(f32::NAN, -10.0), f64::NAN);

        assert_eq!(geometry.logical_size, Size::new(1.0, 1.0));
        assert_eq!(geometry.scale_factor, 1.0);
        assert_eq!(geometry.physical_size(), (1, 1));
    }

    #[test]
    fn bounded_window_channel_replaces_older_same_kind_event_when_full() {
        let (tx, mut rx) = bounded_event_channel(2, window_event_coalesce_key);

        tx.send(key_press('a'))
            .expect("keyboard input should queue");
        tx.send(mouse_move(1.0))
            .expect("first pointer move should queue");
        tx.send(mouse_move(2.0))
            .expect("new pointer move should replace the old pointer move");

        assert!(matches!(
            rx.try_recv().expect("keyboard input should remain queued"),
            WindowEvent::Input(InputEvent::Keyboard { .. })
        ));
        assert!(matches!(
            rx.try_recv().expect("new pointer move should remain queued"),
            WindowEvent::Input(InputEvent::MouseMoved { x, .. }) if x == 2.0
        ));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn bounded_window_channel_evicts_replaceable_event_for_discrete_input() {
        let (tx, mut rx) = bounded_event_channel(2, window_event_coalesce_key);

        tx.send(mouse_move(1.0))
            .expect("pointer move should queue initially");
        tx.send(key_press('a'))
            .expect("first keyboard input should queue");
        tx.send(key_press('b'))
            .expect("discrete input should evict the replaceable pointer move");

        assert!(matches!(
            rx.try_recv()
                .expect("first keyboard input should remain queued"),
            WindowEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('a'),
                    ..
                },
                ..
            })
        ));
        assert!(matches!(
            rx.try_recv()
                .expect("second keyboard input should be queued"),
            WindowEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('b'),
                    ..
                },
                ..
            })
        ));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn bounded_window_channel_rejects_discrete_input_when_only_discrete_events_are_queued() {
        let (tx, mut rx) = bounded_event_channel(1, window_event_coalesce_key);

        tx.send(key_press('a'))
            .expect("first keyboard input should queue");
        assert!(matches!(
            tx.send(key_press('b')),
            Err(TrySendError::Full(WindowEvent::Input(
                InputEvent::Keyboard { .. }
            )))
        ));

        assert!(matches!(
            rx.try_recv().expect("queued keyboard input should remain"),
            WindowEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('a'),
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn bounded_window_channel_preserves_wheel_sequence_phase_order() {
        let id = WheelSequenceId(42);
        let (tx, mut rx) = bounded_event_channel(4, window_event_coalesce_key);
        for event in [
            direct_end(id),
            momentum(id, PointerMomentumPhase::Start),
            momentum(id, PointerMomentumPhase::Update),
            momentum(id, PointerMomentumPhase::End),
        ] {
            tx.send(event).expect("wheel phase must queue");
        }

        let events = std::array::from_fn::<_, 4, _>(|_| {
            rx.try_recv().expect("queued wheel phase must remain")
        });
        assert!(matches!(
            &events[0],
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id: event_id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd { .. }),
            }) if *event_id == id
        ));
        for (event, expected) in events[1..].iter().zip([
            PointerMomentumPhase::Start,
            PointerMomentumPhase::Update,
            PointerMomentumPhase::End,
        ]) {
            assert!(matches!(
                event,
                WindowEvent::WheelSequence(WheelSequenceEvent {
                    id: event_id,
                    kind: WheelSequenceKind::Momentum(PointerMomentumEvent { phase, .. }),
                }) if *event_id == id && *phase == expected
            ));
        }
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[tokio::test]
    async fn bounded_receiver_finishes_after_senders_drop() {
        let (tx, mut rx) = bounded_event_channel(2, window_event_coalesce_key);

        tx.send(WindowEvent::RedrawRequested)
            .expect("redraw should queue");
        drop(tx);

        assert!(matches!(
            rx.recv().await,
            Some(WindowEvent::RedrawRequested)
        ));
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn last_sender_drop_stores_a_wakeup_for_a_not_yet_registered_waiter() {
        // White-box pin for the disconnect wakeup contract: the last-sender
        // drop must leave a stored wakeup (permit) that a waiter registering
        // only *later* still observes — even if a recv implementation
        // registered its `Notified` future only after the empty check, as
        // the pre-fix one did. `notify_waiters` stores nothing for future
        // waiters, which was exactly the lost-wakeup hang on the
        // window-close path.
        let (tx, rx) = bounded_event_channel::<WindowEvent>(2, no_coalescing);
        let inner = std::sync::Arc::clone(&rx.inner);

        drop(tx); // last sender gone; nothing is waiting yet

        tokio::time::timeout(std::time::Duration::from_secs(1), inner.notify.notified())
            .await
            .expect("a waiter registering after the last sender drop must still wake");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recv_returns_none_when_last_sender_drops_mid_wait() {
        // Race the last-sender drop against a receiver parking on an empty
        // queue. The hang window is between `try_recv` observing Empty and
        // the receiver registering with the `Notify`; if the drop lands in
        // it, the old code slept forever (leaking the window task). Looped
        // because the interleaving is scheduler-dependent.
        for _ in 0..200 {
            let (tx, mut rx) = bounded_event_channel::<WindowEvent>(2, no_coalescing);
            let recv_task = tokio::spawn(async move { rx.recv().await });
            tokio::task::yield_now().await; // let the receiver park on Empty
            drop(tx); // last sender gone

            let result = tokio::time::timeout(std::time::Duration::from_secs(1), recv_task)
                .await
                .expect("recv must observe the disconnect, not sleep forever")
                .expect("receiver task must not panic");
            assert!(result.is_none(), "drained channel must finish with None");
        }
    }

    #[test]
    fn wheel_sequence_timestamp_reads_the_wrapped_payload() {
        let direct_timestamp = EventTimestamp::now();
        let direct = WheelSequenceEvent {
            id: WheelSequenceId(1),
            kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart {
                x: 1.0,
                y: 2.0,
                timestamp: direct_timestamp,
            }),
        };
        assert_eq!(direct.timestamp(), direct_timestamp);

        let momentum_timestamp = EventTimestamp::now();
        let momentum = WheelSequenceEvent {
            id: WheelSequenceId(1),
            kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                signal: PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels { x: 0.0, y: -1.0 },
                    x: 1.0,
                    y: 2.0,
                    timestamp: momentum_timestamp,
                },
                phase: PointerMomentumPhase::Update,
            }),
        };
        assert_eq!(momentum.timestamp(), momentum_timestamp);
    }

    #[test]
    fn os_activity_changes_are_never_coalesced() {
        let event = WindowEvent::OsActivityChanged {
            low_power: true,
            reduce_motion: false,
        };
        assert!(window_event_coalesce_key(&event).is_none());
    }

    #[derive(Default)]
    struct CountingWaker(AtomicUsize);

    impl QueueWaker for CountingWaker {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_waking_channel_wakes_on_each_admitted_send_and_on_its_last_sender_drop() {
        let waker = Arc::new(CountingWaker::default());
        let (tx, mut rx) = waking_channel(
            2,
            window_event_coalesce_key,
            Some(Arc::clone(&waker) as Arc<dyn QueueWaker>),
        );
        let woken = || waker.0.load(Ordering::SeqCst);
        tx.send(WindowEvent::RedrawRequested).expect("admitted");
        assert_eq!(woken(), 1);
        drop(tx.clone());
        assert_eq!(woken(), 1, "a sender that is not the last wakes nobody");
        drop(tx);
        assert_eq!(woken(), 2, "the last sender's drop wakes the receiver");
        assert!(matches!(rx.try_recv(), Ok(WindowEvent::RedrawRequested)));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
    }

    #[test]
    fn a_refused_send_wakes_nobody() {
        let waker = Arc::new(CountingWaker::default());
        let (tx, rx) = waking_channel(
            1,
            no_coalescing,
            Some(Arc::clone(&waker) as Arc<dyn QueueWaker>),
        );
        let woken = || waker.0.load(Ordering::SeqCst);
        tx.send(WindowEvent::RedrawRequested).expect("admitted");
        assert_eq!(woken(), 1);
        assert!(matches!(
            tx.send(WindowEvent::RedrawRequested),
            Err(TrySendError::Full(_))
        ));
        assert_eq!(woken(), 1, "a full queue's refusal wakes nobody");
        drop(rx);
        assert!(matches!(
            tx.send(WindowEvent::RedrawRequested),
            Err(TrySendError::Closed(_))
        ));
        assert_eq!(woken(), 1, "a closed queue's refusal wakes nobody");
    }
}
