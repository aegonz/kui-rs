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
//! - **Never blocks**: a send that finds the queue full replaces the
//!   oldest queued event of its kind when it coalesces (a pointer move, a
//!   size, a redraw request, a frame interval), or the oldest queued
//!   pointer move when it is discrete, so discrete events keep their order
//!   and nothing but a move is lost; it is refused otherwise.
//! - **Wakes once per admitted send**: the receiver polls with `try_recv`
//!   on its own thread, woken through its [`QueueWaker`] (the window's
//!   `WakeSlot`), also when the last sender drops.
//!
//! The frame loop drains with a per-frame budget and coalesces replaceable
//! bursts before a frame (`CoalescedWindowEventDrain`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};

use kui_types::Size;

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
    /// The queue is full and holds nothing the event may replace: no
    /// pointer move for a discrete event, none of its own kind for one that
    /// coalesces.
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
}

impl QueueCoalesceKey {
    /// Whether a full queue may drop a queued event of this kind to admit
    /// a discrete one. Only a pointer move, which the next one supersedes:
    /// a dropped size, frame interval or redraw request has no later one
    /// to bring it back, so the discrete event is refused instead (kui-app's
    /// runner keeps a refused event until the channel has room).
    fn yields_to_discrete(self) -> bool {
        matches!(self, Self::PointerMove)
    }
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
    /// Shown what the queue still holds as its receiver drops, before it
    /// drops (the window channel's counts the app events lost).
    left: fn(&VecDeque<T>),
}

impl<T> BoundedQueueInner<T> {
    fn new(
        capacity: usize,
        coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
        waker: Option<Arc<dyn QueueWaker>>,
        left: fn(&VecDeque<T>),
    ) -> Self {
        assert!(capacity > 0, "bounded queue capacity must be non-zero");
        Self {
            queue: std::sync::Mutex::new(VecDeque::with_capacity(capacity)),
            sender_count: AtomicUsize::new(1),
            receiver_alive: AtomicBool::new(true),
            capacity,
            coalesce_key,
            waker,
            left,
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
    /// If the queue is full, an event that coalesces replaces the oldest
    /// queued event of its kind, and a discrete event replaces the oldest
    /// queued pointer move; no other queued event is dropped, so discrete
    /// events keep their order. If neither applies, the event is returned
    /// as [`TrySendError::Full`].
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

    /// The number of queued events, for the sender's `Debug`.
    fn len(&self) -> usize {
        self.inner
            .queue
            .lock()
            .expect("bounded event queue mutex poisoned")
            .len()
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
    /// waking the caller that awaits its reply. The queue's `left` sees
    /// them first. Every app event a send admitted (none is coalesced or
    /// evicted) is among them or was received; every later send is
    /// refused as closed.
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
        (self.inner.left)(&queued);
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

/// A bounded queue whose admitted sends and last-sender drop also call
/// `waker`, and whose receiver's drop shows `left` what it still holds.
fn waking_channel<T>(
    capacity: usize,
    coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
    waker: Option<Arc<dyn QueueWaker>>,
    left: fn(&VecDeque<T>),
) -> (BoundedEventSender<T>, BoundedEventReceiver<T>) {
    let inner = Arc::new(BoundedQueueInner::new(capacity, coalesce_key, waker, left));
    (
        BoundedEventSender {
            inner: inner.clone(),
        },
        BoundedEventReceiver { inner },
    )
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
        return queue.iter().position(|queued| {
            coalesce_key(queued).is_some_and(QueueCoalesceKey::yields_to_discrete)
        });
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
/// | `WheelSequence` | Ordered host wheel provenance and OS momentum | High |
#[derive(Debug, Clone)]
pub enum WindowEvent {
    /// The window was resized.
    ///
    /// The window loop should resize the surface and re-render.
    Resized {
        /// New logical window size plus the current display scale.
        geometry: WindowGeometry,
    },

    /// The window's scale factor changed (HiDPI changes).
    ///
    /// The window loop should update scale-dependent rendering and resize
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
    /// frames we submit. The window loop suspends rendering while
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

    /// The OS asked the app something as a whole: a link with one of its
    /// URL schemes, or files to open (the app event route,
    /// [`crate::app::app_events`]). Sent to the owner window only, in order
    /// with its input; never dropped by a full channel (it waits in the
    /// window's outbox).
    App(crate::app::app_events::AppEvent),

    /// The operating-system motion or power preference changed (`F-219`).
    SystemPreferencesChanged {
        /// Whether OS "Reduce Motion" is enabled.
        reduce_motion: bool,
        /// Whether OS Low Power Mode is enabled.
        low_power: bool,
    },

    /// The operating system's input settings changed (F-928): the
    /// track-click choice's observer reported a change (F-978), or the app
    /// read Full Keyboard Access after a Tab (B-pop2), and found them
    /// changed since it last gave them
    /// ([`crate::window::InputPreferences`]). In order with the window's
    /// input: what came before it reads the old settings. Not coalesced:
    /// rare, and the newest one is applied last.
    InputPreferencesChanged(crate::window::InputPreferences),

    /// The user's locale facts changed: the host read them again after the
    /// OS said they may have, and found them different from what it last
    /// sent. Each value is whole and numbered ([`kui_locale::LocaleFacts`]),
    /// and the window applies only the newest. In order with the window's
    /// input: what came before it reads the old facts. Not coalesced: rare,
    /// and the newest one is applied last.
    LocaleChanged(kui_locale::LocaleFacts),

    /// The app resigned active (`false`) or became active (`true`)
    /// ([`crate::app::background::ActiveWatch`]): the window's tooltips
    /// open only while it is active. In order with the window's input: what
    /// came before it is dispatched first. Not coalesced: rare, and the
    /// newest one is applied last.
    AppActiveChanged {
        /// Whether the app is active now.
        active: bool,
    },

    /// Component-level input event.
    ///
    /// This wraps all input types (mouse, keyboard, etc.) in a unified
    /// format suitable for the component system.
    Input(InputEvent),

    /// Stateless pointer-signal sample (wheel / precision scroll).
    PointerSignal(PointerSignalEvent),

    /// Host-only direct-wheel/OS-momentum provenance envelope.
    ///
    /// It wraps the gesture or signal payload with its provenance; the core
    /// that handles wheel input (S9c) reads both.
    WheelSequence(WheelSequenceEvent),

    /// The refresh period derived from the window's monitor has changed.
    ///
    /// Sent when the window moves between monitors with different refresh
    /// rates, or when the scale factor change implies a new
    /// `current_monitor`. The window loop hands the new period to its frame
    /// scheduler (`kui_frame::SchedulerEvent::Period`) and its link, so the
    /// slot grid follows the display (KUI v2 V1).
    FrameIntervalChanged {
        /// The new per-frame interval (e.g. `Duration::from_millis(16)`
        /// for 60 Hz, `Duration::from_micros(8_333)` for 120 Hz).
        interval: std::time::Duration,
    },

    /// The window moved to another display, or its display changed rate, kind,
    /// or maximum drawable pixel size.
    ///
    /// The window loop's pacer follows `display` (`kui_frame::Pacer::follow`,
    /// resetting its presented grid, floor and skip state only when the
    /// display id, kind or rate changed), and the loop and core receive the
    /// screen's new maximum drawable pixel size (`max_drawable_px`). Not
    /// coalesced: a move or mode change is rare, and the newest one is applied
    /// last.
    DisplayChanged {
        /// The display, as the pacer reads it.
        display: kui_frame::PaceDisplay,
        /// The screen's maximum drawable size in device pixels (screen frame
        /// times backing scale on macOS), when known.
        max_drawable_px: Option<(u32, u32)>,
    },

    /// The window entered or left full screen. The window loop gives a
    /// full-screen window three drawables on every display, with no drop
    /// after a rest, and a window its display's count again, dropped after
    /// a rest on a display that wants three ([`crate::app::rest_drawables`]).
    /// Not coalesced: rare, and the newest one is applied last.
    ///
    /// A loop starts windowed. A host that never sends this runs full
    /// screen with the window's counts, and on the direct-to-display path
    /// two drawables make every acquire wait for a flip (F-166).
    PresentationChanged {
        /// The window's presentation now.
        presentation: crate::window::WindowPresentation,
    },
}

// Every event waits in its window's channel by value, and the channel sets
// aside room for `WINDOW_EVENT_CHANNEL_CAPACITY` of them as it is made; a
// variant that grows `WindowEvent` past its pin grows every slot there.
// `metrics` adds what the host knew of the OS event time to every stamp
// (`EventTimestamp`, 40 bytes without it, 64 with it).
#[cfg(not(feature = "metrics"))]
const _: () = assert!(size_of::<WindowEvent>() <= 112);
#[cfg(feature = "metrics")]
const _: () = assert!(size_of::<WindowEvent>() <= 136);

/// Sender half of a per-window event channel.
///
/// Held by the main thread. Sending is non-blocking and bounded, and an
/// admitted send wakes the window's UI thread.
pub type WindowEventTx = BoundedEventSender<WindowEvent>;

/// Receiver half of a per-window event channel, drained with `try_recv` on
/// the window's UI thread.
pub type WindowEventRx = BoundedEventReceiver<WindowEvent>;

/// Creates a bounded per-window event channel whose admitted sends, and the
/// drop of its last sender, wake `waker` (the window's `WakeSlot`, which
/// signals `EVENT`).
///
/// The app events still in it when its receiver drops are counted, with a
/// warning.
pub fn create_window_channel(waker: Arc<dyn QueueWaker>) -> (WindowEventTx, WindowEventRx) {
    waking_channel(
        WINDOW_EVENT_CHANNEL_CAPACITY,
        window_event_coalesce_key,
        Some(waker),
        window_events_left,
    )
}

/// What a window's channel still held as its receiver dropped: the window's
/// loop ended (its close or the app's quit, its UI thread's death, or a
/// loop dropped unrun when its thread could not start). The app events
/// among them were never handled (a link, files to open), so they are
/// counted, with a warning; the rest mean nothing once the loop has ended.
/// An app event sent after this is refused as closed, and the sender counts
/// it (kui-app's runner).
fn window_events_left(queued: &VecDeque<WindowEvent>) {
    let lost = queued
        .iter()
        .filter(|event| matches!(event, WindowEvent::App(_)))
        .count();
    if lost > 0 {
        tracing::warn!(
            lost,
            "app events still in the window's channel when its loop ended: dropped, unhandled"
        );
    }
}

fn window_event_coalesce_key(event: &WindowEvent) -> Option<QueueCoalesceKey> {
    match event {
        WindowEvent::Resized { .. } | WindowEvent::ScaleFactorChanged { .. } => {
            Some(QueueCoalesceKey::SurfaceSize)
        }
        WindowEvent::RedrawRequested => Some(QueueCoalesceKey::Redraw),
        WindowEvent::Input(InputEvent::MouseMoved { .. }) => Some(QueueCoalesceKey::PointerMove),
        WindowEvent::FrameIntervalChanged { .. } => Some(QueueCoalesceKey::FrameInterval),
        WindowEvent::Input(_)
        | WindowEvent::PointerSignal(_)
        | WindowEvent::WheelSequence(_)
        | WindowEvent::Occluded { .. }
        | WindowEvent::DisplayChanged { .. }
        | WindowEvent::PresentationChanged { .. }
        | WindowEvent::ThemeChanged { .. }
        | WindowEvent::App(_)
        | WindowEvent::SystemPreferencesChanged { .. }
        | WindowEvent::InputPreferencesChanged(_)
        | WindowEvent::LocaleChanged(_)
        | WindowEvent::AppActiveChanged { .. } => None,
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
                text: Some(key.to_string().into()),
                command: None,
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

    fn bounded_event_channel<T>(
        capacity: usize,
        coalesce_key: fn(&T) -> Option<QueueCoalesceKey>,
    ) -> (BoundedEventSender<T>, BoundedEventReceiver<T>) {
        waking_channel(capacity, coalesce_key, None, left_alone)
    }

    /// A queue's `left` that looks at nothing.
    fn left_alone<T>(_: &VecDeque<T>) {}

    fn no_coalescing<T>(_event: &T) -> Option<QueueCoalesceKey> {
        None
    }

    #[test]
    fn window_geometry_converts_logical_size_to_physical_density() {
        let geometry = WindowGeometry::from_logical_pixels(800, 600, 2.0);

        assert_eq!(geometry.logical_size, Size::new(800.0, 600.0));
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

    /// What a receiver holds, oldest first, by kind.
    fn drained(rx: &mut BoundedEventReceiver<WindowEvent>) -> Vec<String> {
        let mut kinds = Vec::new();
        while let Ok(event) = rx.try_recv() {
            kinds.push(match event {
                WindowEvent::Resized { geometry } => {
                    format!("size {}", geometry.logical_size.width)
                }
                WindowEvent::ScaleFactorChanged { geometry } => {
                    format!("scale {}", geometry.scale_factor)
                }
                WindowEvent::Input(InputEvent::MouseMoved { x, .. }) => format!("move {x}"),
                WindowEvent::Input(InputEvent::Keyboard {
                    event: KeyboardEvent::Pressed { key, .. },
                    ..
                }) => format!("key {key:?}"),
                _ => "other".to_owned(),
            });
        }
        kinds
    }

    fn size(width: u32, scale: f64) -> WindowEvent {
        WindowEvent::Resized {
            geometry: WindowGeometry::from_logical_pixels(width, 600, scale),
        }
    }

    /// A discrete event takes the place of a pointer move queued behind a
    /// size, and the size stays.
    #[test]
    fn a_discrete_event_takes_a_pointer_moves_place_behind_a_size() {
        let (tx, mut rx) = bounded_event_channel(3, window_event_coalesce_key);
        tx.send(size(800, 2.0)).expect("a size should queue");
        tx.send(mouse_move(1.0)).expect("a move should queue");
        tx.send(key_press('a')).expect("a key should queue");
        tx.send(key_press('b'))
            .expect("a key should take the move's place");
        assert_eq!(
            drained(&mut rx),
            ["size 800", "key Character('a')", "key Character('b')"]
        );
    }

    /// In a full queue a size replaces the oldest queued size, a scale
    /// change included (both carry the whole geometry).
    #[test]
    fn a_size_replaces_the_oldest_size_when_full() {
        let (tx, mut rx) = bounded_event_channel(2, window_event_coalesce_key);
        tx.send(size(800, 2.0)).expect("a size should queue");
        tx.send(key_press('a')).expect("a key should queue");
        tx.send(WindowEvent::ScaleFactorChanged {
            geometry: WindowGeometry::from_logical_pixels(800, 600, 1.0),
        })
        .expect("a scale change should replace the size");
        assert_eq!(drained(&mut rx), ["key Character('a')", "scale 1"]);

        tx.send(size(800, 2.0)).expect("a size should queue");
        tx.send(key_press('a')).expect("a key should queue");
        tx.send(size(1024, 2.0))
            .expect("a size should replace the size");
        assert_eq!(drained(&mut rx), ["key Character('a')", "size 1024"]);
    }

    /// An event that coalesces, with none of its kind queued, is refused
    /// rather than take a pointer move's place.
    #[test]
    fn an_event_that_coalesces_takes_no_other_kinds_place() {
        let (tx, mut rx) = bounded_event_channel(2, window_event_coalesce_key);
        tx.send(mouse_move(1.0)).expect("a move should queue");
        tx.send(key_press('a')).expect("a key should queue");
        assert!(matches!(
            tx.send(size(800, 2.0)),
            Err(TrySendError::Full(WindowEvent::Resized { .. }))
        ));
        assert_eq!(drained(&mut rx), ["move 1", "key Character('a')"]);
    }

    /// A discrete event never takes the place of a queued size, frame
    /// interval or redraw request: none has a later one to bring it back.
    #[test]
    fn bounded_window_channel_rejects_discrete_input_rather_than_drop_a_size_interval_or_redraw() {
        let (tx, mut rx) = bounded_event_channel(3, window_event_coalesce_key);
        tx.send(WindowEvent::Resized {
            geometry: WindowGeometry::from_logical_pixels(800, 600, 2.0),
        })
        .expect("a size should queue");
        tx.send(WindowEvent::FrameIntervalChanged {
            interval: std::time::Duration::from_micros(8_333),
        })
        .expect("a frame interval should queue");
        tx.send(WindowEvent::RedrawRequested)
            .expect("a redraw request should queue");

        assert!(matches!(
            tx.send(key_press('a')),
            Err(TrySendError::Full(WindowEvent::Input(
                InputEvent::Keyboard { .. }
            )))
        ));
        assert!(matches!(
            rx.try_recv().expect("the size should remain"),
            WindowEvent::Resized { .. }
        ));
        assert!(matches!(
            rx.try_recv().expect("the frame interval should remain"),
            WindowEvent::FrameIntervalChanged { .. }
        ));
        assert!(matches!(
            rx.try_recv().expect("the redraw request should remain"),
            WindowEvent::RedrawRequested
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
            left_alone,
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
            left_alone,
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

    /// The app events a window's channel still holds as its receiver drops
    /// (the loop ended: SHUTDOWN, the UI thread's death, a loop that never
    /// ran) are counted in one warning; input left with them is not, and a
    /// channel that held none warns of nothing. A send after the drop is
    /// refused as closed: its sender counts it. (macOS only: the log
    /// capture is the macOS `ns_string` module's.)
    #[cfg(target_os = "macos")]
    #[test]
    fn a_window_channel_counts_the_app_events_left_at_its_receivers_drop() {
        use crate::ns_string::testing::logged;

        fn app_event(n: u32) -> WindowEvent {
            WindowEvent::App(crate::app::app_events::AppEvent::OpenUrl(format!(
                "kuiproof://left/{n}"
            )))
        }

        let (tx, mut rx) = create_window_channel(Arc::new(CountingWaker::default()));
        for event in [app_event(1), key_press('a'), app_event(2), app_event(3)] {
            tx.send(event).expect("admitted");
        }
        assert!(
            matches!(rx.try_recv(), Ok(WindowEvent::App(_))),
            "one handled"
        );
        let lines = logged(tracing::Level::WARN, || drop(rx));
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("lost=2") && lines[0].contains("app events still in the window's"),
            "{lines:?}"
        );
        assert!(matches!(
            tx.send(app_event(4)),
            Err(TrySendError::Closed(_))
        ));

        let (tx, rx) = create_window_channel(Arc::new(CountingWaker::default()));
        tx.send(key_press('b')).expect("admitted");
        tx.send(WindowEvent::RedrawRequested).expect("admitted");
        let lines = logged(tracing::Level::WARN, || drop(rx));
        assert!(lines.is_empty(), "no app event left: {lines:?}");
    }
}
