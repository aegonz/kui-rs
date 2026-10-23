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
use std::sync::{Arc, OnceLock};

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
        self.send(WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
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
