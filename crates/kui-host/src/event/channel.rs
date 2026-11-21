//! The per-window event channel: the main thread's sends to a window's
//! frame thread.
//!
//! # Why per-window channels?
//!
//! - Each window's events are drained by its own frame thread, so a busy
//!   window never holds up another's input.
//! - Closing a window drops its channel's last sender, which ends its loop.
//!
//! # Why bounded?
//!
//! The winit thread must never block, and an unbounded queue hides a
//! runaway producer until memory runs out. The queue is small and bounded,
//! and every send is immediate:
//!
//! - **Never blocks**: a send that finds the queue full evicts an older
//!   replaceable event (a pointer move, a resize, a redraw, a frame
//!   interval, a background) when that keeps discrete input in order, and
//!   is refused otherwise.
//! - **Wakes once per admitted send**: the receiver polls with `try_recv`
//!   on its own thread, woken through its [`QueueWaker`] (the window's
//!   `WakeSlot`), also when the last sender drops.
//!
//! The frame loop drains with a per-frame budget and coalesces replaceable
//! bursts before a frame (`CoalescedWindowEventDrain`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};

use kui_types::{Color, Size};

use crate::input::{EventTimestamp, InputEvent, PointerGestureEvent, PointerSignalEvent};
use crate::window::SystemColorScheme;

/// Why a non-blocking receive returned no event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    /// The queue is empty and a sender is still alive.
    Empty,
    /// The queue is empty and every sender dropped.
    Disconnected,
}

/// Why a send was refused; the event comes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrySendError<T> {
    /// The queue is full and holds no replaceable event to evict.
    Full(T),
    /// The receiver dropped.
    Closed(T),
}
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
    /// The window's background: only the newest colour matters.
    Background,
}

/// Wakes a receiver that polls with `try_recv` instead of awaiting: the
/// window channel's UI thread. Called after every admitted send and when
/// the last sender drops.
pub trait QueueWaker: Send + Sync + 'static {
    /// Wake the receiver.
    fn wake(&self);
}

struct BoundedQueueInner<T> {
    queue: std::sync::Mutex<VecDeque<T>>,
    sender_count: AtomicUsize,
    receiver_alive: AtomicBool,
    capacity: usize,
    coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
    /// Woken on every admitted send and on the last sender's drop (the
    /// window channel's `WakeSlot`).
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
        if self.inner.sender_count.fetch_sub(1, Ordering::AcqRel) == 1
            && let Some(waker) = &self.inner.waker
        {
            waker.wake();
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
                Ok(())
            } else if let Some(eviction_index) = eviction_index(
                &queue,
                event.as_ref().expect("event should still be available"),
                self.inner.coalesce_key,
            ) {
                queue.remove(eviction_index);
                queue.push_back(event.take().expect("event should still be available"));
                Ok(())
            } else {
                Err(TrySendError::Full(
                    event.take().expect("event should still be available"),
                ))
            }
        };

        match result {
            Ok(()) => {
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
        drop(queued);
    }
}

impl<T> BoundedEventReceiver<T> {
    /// Try to receive one event without waiting.
    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        let mut queue = self
            .inner
            .queue
            .lock()
            .expect("bounded event queue mutex poisoned");
        if let Some(event) = queue.pop_front() {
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
    pub fn is_disconnected(&self) -> bool {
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
pub fn plain_channel<T>(capacity: usize) -> (BoundedEventSender<T>, BoundedEventReceiver<T>) {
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
    pub fn timestamp(&self) -> EventTimestamp {
        match &self.kind {
            WheelSequenceKind::Direct(gesture) => gesture.timestamp(),
            WheelSequenceKind::Momentum(momentum) => momentum.signal.timestamp(),
        }
    }
}

/// Maximum timestamp gap accepted by both producer and container handoff.
pub const MOMENTUM_PHASE_HANDOFF_WINDOW: std::time::Duration = std::time::Duration::from_millis(50);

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

    /// The window is on another display, or its display changed rate or
    /// kind. The window loop's pacer follows it (`kui_frame::Pacer::follow`):
    /// its presented grid, floor and skip state reset, and the layer takes
    /// the drawable count the display wants. Not coalesced: a move is rare,
    /// and the newest one is applied last.
    DisplayChanged {
        /// The display, as the pacer reads it.
        display: kui_frame::PaceDisplay,
    },

    /// The window entered or left full screen. The window loop keeps the
    /// display's drawable count while it is full screen, and drops it after
    /// a rest only while it is not ([`crate::app::rest_drawables`]). Not
    /// coalesced: rare, and the newest one is applied last.
    ///
    /// A loop starts windowed. A host that never sends this gets the drop
    /// in full screen too, and on the direct-to-display path a burst's
    /// first eight frames then wait for a flip each (F-166).
    PresentationChanged {
        /// The window's presentation now.
        presentation: crate::window::placement::WindowPresentation,
    },

    /// The window's background changed (`WindowHandle::set_background`).
    ///
    /// The main thread has already set the layer's colour; the window task
    /// stages the new clear colour and one full repaint for the render
    /// thread.
    Background {
        /// The new background colour.
        color: Color,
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
pub fn create_window_channel(waker: Arc<dyn QueueWaker>) -> (WindowEventTx, WindowEventRx) {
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
        WindowEvent::Background { .. } => Some(QueueCoalesceKey::Background),
        WindowEvent::Input(_)
        | WindowEvent::PointerSignal(_)
        | WindowEvent::PointerGesture(_)
        | WindowEvent::WheelSequence(_)
        | WindowEvent::Occluded { .. }
        | WindowEvent::DisplayChanged { .. }
        | WindowEvent::PresentationChanged { .. }
        | WindowEvent::ThemeChanged { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::input::{
        EventTimestamp, Key, KeyboardEvent, Modifiers, PhysicalKey, PointerGestureEvent,
        PointerSignalEvent, ScrollDelta,
    };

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
    fn a_newer_background_replaces_the_queued_one_on_a_full_queue() {
        let (tx, mut rx) = bounded_event_channel(1, window_event_coalesce_key);
        tx.send(WindowEvent::Background {
            color: Color::rgb(1, 1, 1),
        })
        .expect("the first colour queues");
        tx.send(WindowEvent::Background {
            color: Color::rgb(2, 2, 2),
        })
        .expect("the newer colour replaces the queued one");
        assert!(matches!(
            rx.try_recv().expect("the newest colour is queued"),
            WindowEvent::Background { color } if color == Color::rgb(2, 2, 2)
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
