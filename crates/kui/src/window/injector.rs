//! Test-rig input injection into a live window (`testing`).
//!
//! kui-canary's windowed tier (T3) drives real windows with synthetic pointer,
//! wheel and focus input and with live resizes. Input goes through the same
//! per-window [`WindowEventTx`] the winit main thread uses, so it takes the
//! production path: queue coalescing, the window task's drain, the V0
//! FrameTimings input stamps and the produce loop. A resize request goes to
//! the native window, so the OS delivers a real `Resized` event.
//!
//! The registry holds one sender clone per open session and the event loop
//! removes it when the window closes, so the channel still closes and the
//! window task still exits. [`WindowInjector`] holds only the session id and
//! looks the sender up per call: a handle kept after close keeps nothing alive.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::mpsc::error::TrySendError;

use crate::component::{EventTimestamp, InputEvent, PointerSignalEvent};
use crate::event::{WindowEvent, WindowEventTx};
use crate::input::{Modifiers, MouseButton, ScrollDelta};
use crate::window::WindowSessionId;

/// Resizes a native window.
pub trait NativeResize: Send + Sync {
    /// Ask the OS for a new logical inner size.
    fn request_logical_inner_size(&self, width: u32, height: u32);
}

impl NativeResize for winit::window::Window {
    fn request_logical_inner_size(&self, width: u32, height: u32) {
        let _ = self.request_inner_size(winit::dpi::LogicalSize::new(
            f64::from(width),
            f64::from(height),
        ));
    }
}

/// Why an injection failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectError {
    /// The queue is full and held nothing replaceable.
    QueueFull,
    /// The session is not open.
    Closed,
}

impl fmt::Display for InjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull => write!(f, "window event queue is full"),
            Self::Closed => write!(f, "window session is not open"),
        }
    }
}

impl std::error::Error for InjectError {}

struct Registered {
    events: WindowEventTx,
    native: Arc<dyn NativeResize>,
}

type Registry = Mutex<HashMap<WindowSessionId, Registered>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register an opening window; the event loop calls this.
pub(crate) fn register(
    session_id: WindowSessionId,
    events: WindowEventTx,
    native: Arc<dyn NativeResize>,
) {
    registry()
        .lock()
        .insert(session_id, Registered { events, native });
}

/// Drop a closing window's sender; the event loop calls this.
pub(crate) fn unregister(session_id: WindowSessionId) {
    let removed = registry().lock().remove(&session_id);
    drop(removed);
}

/// The injector for an open session.
pub fn window_injector(session_id: WindowSessionId) -> Option<WindowInjector> {
    registry()
        .lock()
        .contains_key(&session_id)
        .then_some(WindowInjector { session_id })
}

/// Injects input into one open window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowInjector {
    session_id: WindowSessionId,
}

impl WindowInjector {
    /// The target session.
    pub const fn session_id(self) -> WindowSessionId {
        self.session_id
    }

    /// Enqueue one event on the window's channel.
    pub fn send(self, event: WindowEvent) -> Result<(), InjectError> {
        let registry = registry().lock();
        let entry = registry.get(&self.session_id).ok_or(InjectError::Closed)?;
        entry.events.send(event).map_err(|error| match error {
            TrySendError::Full(_) => InjectError::QueueFull,
            TrySendError::Closed(_) => InjectError::Closed,
        })
    }

    /// A pointer move to logical window coordinates.
    pub fn mouse_moved(self, x: f32, y: f32) -> Result<(), InjectError> {
        self.mouse_moved_at(x, y, EventTimestamp::now())
    }

    /// A pointer move stamped `timestamp` by the caller, which may have
    /// stamped it some time before this send: a rig that delays between
    /// the two plants that delay ahead of the window task's dequeue.
    pub fn mouse_moved_at(
        self,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    ) -> Result<(), InjectError> {
        self.send(WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y,
            timestamp,
        }))
    }

    /// A left-button press or release.
    pub fn mouse_button(self, pressed: bool, x: f32, y: f32) -> Result<(), InjectError> {
        self.send(WindowEvent::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            modifiers: Modifiers::empty(),
            x,
            y,
            timestamp: EventTimestamp::now(),
        }))
    }

    /// A pixel-delta wheel sample.
    pub fn scroll(self, dx: f64, dy: f64, x: f32, y: f32) -> Result<(), InjectError> {
        self.send(WindowEvent::PointerSignal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x,
            y,
            timestamp: EventTimestamp::now(),
        }))
    }

    /// A window focus change routed like the OS one.
    pub fn window_focus(self, focused: bool) -> Result<(), InjectError> {
        let timestamp = EventTimestamp::now();
        let event = if focused {
            InputEvent::WindowFocusGained { timestamp }
        } else {
            InputEvent::WindowFocusLost { timestamp }
        };
        self.send(WindowEvent::Input(event))
    }

    /// Ask the native window for a new logical inner size.
    ///
    /// The registry lock is released before the call: winit may block on the
    /// main thread, which takes the same lock when a window closes.
    pub fn request_inner_size(self, width: u32, height: u32) -> Result<(), InjectError> {
        let native = registry()
            .lock()
            .get(&self.session_id)
            .map(|entry| Arc::clone(&entry.native))
            .ok_or(InjectError::Closed)?;
        native.request_logical_inner_size(width, height);
        Ok(())
    }
}

/// The spin the drawing thread plants after each drawable it acquires, in
/// nanoseconds (0: none).
static PLANTED_DRAWING_WORK_NS: AtomicU64 = AtomicU64::new(0);

/// The spin the drawing thread plants before each drawable acquire, in
/// nanoseconds (0: none).
static PLANTED_DRAWABLE_WAIT_NS: AtomicU64 = AtomicU64::new(0);

/// Plant `delay` of busy work on every window's drawing thread, right after
/// each drawable acquire (`Duration::ZERO` removes it).
///
/// A rig that checks what a report calls drawing work plants a known delay
/// there and reads it back. The spin keeps the thread on its core, as real
/// encode work would; it compiles only with `testing`.
pub fn plant_drawing_work(delay: Duration) {
    PLANTED_DRAWING_WORK_NS.store(nanos(delay), Ordering::Relaxed);
}

/// Plant `delay` of busy work on every window's drawing thread, right
/// before each drawable acquire (`Duration::ZERO` removes it).
///
/// The spin runs after the frame's take and check, inside what a report
/// calls the drawable wait. It compiles only with `testing`.
pub fn plant_drawable_wait(delay: Duration) {
    PLANTED_DRAWABLE_WAIT_NS.store(nanos(delay), Ordering::Relaxed);
}

fn nanos(delay: Duration) -> u64 {
    u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX)
}

/// Spin for the planted drawing work, if any; the surface calls it after
/// each acquire.
#[inline]
pub(crate) fn spin_planted_drawing_work() {
    spin(&PLANTED_DRAWING_WORK_NS);
}

/// Spin for the planted drawable wait, if any; the surface calls it before
/// each acquire.
#[inline]
pub(crate) fn spin_planted_drawable_wait() {
    spin(&PLANTED_DRAWABLE_WAIT_NS);
}

fn spin(planted: &AtomicU64) {
    let nanos = planted.load(Ordering::Relaxed);
    if nanos == 0 {
        return;
    }
    let until = Instant::now() + Duration::from_nanos(nanos);
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;
    use crate::app::wake::WakeSlot;
    use crate::event::create_window_channel;

    #[derive(Default)]
    struct RecordingResize {
        requests: Mutex<Vec<(u32, u32)>>,
    }

    impl NativeResize for RecordingResize {
        fn request_logical_inner_size(&self, width: u32, height: u32) {
            self.requests.lock().push((width, height));
        }
    }

    /// The planted drawing work spins for its delay, and for nothing once
    /// removed. No other test plants it.
    #[test]
    fn planted_drawing_work_spins_for_its_delay() {
        plant_drawing_work(Duration::from_millis(2));
        let started = Instant::now();
        spin_planted_drawing_work();
        let planted = started.elapsed();
        plant_drawing_work(Duration::ZERO);
        let started = Instant::now();
        spin_planted_drawing_work();
        let removed = started.elapsed();
        assert!(planted >= Duration::from_millis(2), "{planted:?}");
        assert!(removed < Duration::from_millis(1), "{removed:?}");
    }

    /// The planted drawable wait spins for its delay, and for nothing once
    /// removed. No other test plants it.
    #[test]
    fn a_planted_drawable_wait_spins_for_its_delay() {
        plant_drawable_wait(Duration::from_millis(2));
        let started = Instant::now();
        spin_planted_drawable_wait();
        let planted = started.elapsed();
        plant_drawable_wait(Duration::ZERO);
        let started = Instant::now();
        spin_planted_drawable_wait();
        let removed = started.elapsed();
        assert!(planted >= Duration::from_millis(2), "{planted:?}");
        assert!(removed < Duration::from_millis(1), "{removed:?}");
    }

    /// A caller's stamp reaches the window task as given, however long
    /// after it was taken the event is sent.
    #[test]
    fn a_stamped_move_keeps_the_callers_stamp() {
        let (events, mut receiver) = create_window_channel(WakeSlot::new());
        let session = WindowSessionId::next();
        register(session, events, Arc::new(RecordingResize::default()));
        let injector = window_injector(session).expect("registered");
        let stamped = EventTimestamp::now();
        injector
            .mouse_moved_at(3.0, 4.0, stamped)
            .expect("the channel is open");
        unregister(session);
        let Ok(WindowEvent::Input(InputEvent::MouseMoved { timestamp, .. })) = receiver.try_recv()
        else {
            panic!("the stamped move");
        };
        assert_eq!(
            (timestamp.instant, timestamp.received),
            (stamped.instant, stamped.received)
        );
    }

    #[test]
    fn injected_input_reaches_the_window_channel_in_order() {
        let (events, mut receiver) = create_window_channel(WakeSlot::new());
        let session = WindowSessionId::next();
        register(session, events, Arc::new(RecordingResize::default()));
        let injector = window_injector(session).expect("registered session");
        injector.mouse_moved(10.0, 20.0).expect("move sent");
        injector
            .scroll(0.0, -24.0, 10.0, 20.0)
            .expect("scroll sent");
        injector.window_focus(false).expect("focus sent");
        assert!(matches!(
            receiver.try_recv(),
            Ok(WindowEvent::Input(InputEvent::MouseMoved { x, y, .. })) if x == 10.0 && y == 20.0
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WindowEvent::PointerSignal(
                PointerSignalEvent::Scroll { .. }
            ))
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(WindowEvent::Input(InputEvent::WindowFocusLost { .. }))
        ));
        unregister(session);
    }

    #[test]
    fn unregistering_drops_the_sender_so_the_window_task_can_exit() {
        let (events, mut receiver) = create_window_channel(WakeSlot::new());
        let session = WindowSessionId::next();
        register(session, events, Arc::new(RecordingResize::default()));
        unregister(session);
        assert!(matches!(
            receiver.try_recv(),
            Err(TryRecvError::Disconnected)
        ));
        assert!(window_injector(session).is_none());
    }

    #[test]
    fn a_handle_outliving_its_window_reports_closed() {
        let (events, _receiver) = create_window_channel(WakeSlot::new());
        let session = WindowSessionId::next();
        register(session, events, Arc::new(RecordingResize::default()));
        let injector = window_injector(session).expect("registered session");
        unregister(session);
        assert_eq!(injector.mouse_moved(1.0, 1.0), Err(InjectError::Closed));
        assert_eq!(
            injector.request_inner_size(800, 600),
            Err(InjectError::Closed)
        );
    }

    #[test]
    fn resize_requests_go_to_the_native_window() {
        let (events, _receiver) = create_window_channel(WakeSlot::new());
        let session = WindowSessionId::next();
        let native = Arc::new(RecordingResize::default());
        register(session, events, native.clone());
        let injector = window_injector(session).expect("registered session");
        injector
            .request_inner_size(1280, 800)
            .expect("resize requested");
        assert_eq!(*native.requests.lock(), vec![(1280, 800)]);
        unregister(session);
    }
}
