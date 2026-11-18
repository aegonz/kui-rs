//! Window management and tracking.
//!
//! This module provides the [`WindowManager`] which maintains a registry of
//! all open windows and their associated resources. It handles the mapping
//! between kui's [`WindowId`] and winit's native window identifiers.

use rustc_hash::FxHashMap;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use winit::window::Window;

use super::WindowId;
use crate::accessibility::AccessKitWinitAdapter;
use crate::app::host_calls::HostCallCell;
use crate::event::WindowEventTx;
use crate::window::DisplayInfo;

/// An entry in the window manager containing a window and its event channel.
///
/// `WindowEntry` is minimal - it only holds what's needed for event routing
/// on the main thread. No rendering resource lives there: the container is
/// the window's `WindowTask`'s, on the window's UI thread, and the surface
/// and renderer are its render thread's.
///
/// # Architecture
///
/// ```text
/// Main Thread                         UI Thread (one per window)
/// ┌─────────────────────────┐        ┌─────────────────────────────────┐
/// │ WindowEntry             │        │ WindowTask                      │
/// │ ├── window: Arc<Window> │        │ ├── container: ViewContainer    │
/// │ ├── event_tx ───────────────────►│ ├── event_rx                    │
/// │ │   (fire & forget)     │        │ ├── host_calls (writes)         │
/// │ └── host_calls ◄─────────────────│ └── render thread handle        │
/// │     (taken, then made)  │        │     (surface and renderer live  │
/// └─────────────────────────┘        │      on the render thread)      │
///                                    └─────────────────────────────────┘
/// ```
pub(crate) struct WindowEntry {
    /// The winit window handle wrapped in an `Arc` for shared ownership.
    pub window: Arc<Window>,

    /// Sender for this window's event channel.
    ///
    /// Used by the main thread to send events (mouse, keyboard, resize)
    /// to the window's loop on its UI thread; each admitted send wakes it.
    /// Once this sender and the entry's other senders are dropped (on window
    /// close), the loop's `try_recv` reports the disconnect and the loop
    /// ends.
    pub event_tx: WindowEventTx,

    /// This window's host-call cell: its UI thread writes cursor,
    /// pointer-grab and IME calls into it and wakes the host with
    /// `HostWake::HostCalls`; the host takes and makes them.
    pub host_calls: Arc<HostCallCell>,

    /// AccessKit platform adapter for this window.
    pub accessibility_adapter: AccessKitWinitAdapter,

    /// The display this window was last read on: it debounces the
    /// `kui::display` log line, and the period seed (S-06) reads it.
    pub last_display_info: RefCell<Option<DisplayInfo>>,

    /// The frame interval the window task last got from the host: the one
    /// its scheduler was created with, then each `FrameIntervalChanged`
    /// that was delivered. An unchanged interval is not sent again.
    pub last_frame_interval: Cell<Option<Duration>>,

    /// Keeps a CV-driven window's shared CVDisplayLink registration on the
    /// display the window is on; `None` for the NSView link and the grid.
    /// `create_window` sets it (in `window_vsync`), and `window_event` calls
    /// it.
    pub vsync_follower: Option<crate::app::vsync_select::DisplayFollower>,

    /// The window's wake slot, told when the window changes display: the
    /// render thread's display depth belongs to one display. `create_window`
    /// sets it.
    pub wake: Option<Arc<crate::app::wake::WakeSlot>>,

    /// Lets the window's render thread present once the system reports the
    /// window visible; `handle_occluded` takes it on the first visible
    /// report. `create_window` sets it.
    pub first_present: Option<crate::app::FirstPresentRelease>,

    /// A resize or scale change reached the window while its first present
    /// was held: on the visible report the window task, not the host,
    /// releases it, once the frame at the new geometry is published.
    pub geometry_while_held: bool,

    /// The window's timings, for the show and visibility stamps
    /// (`metrics`). `create_window` sets it.
    #[cfg(feature = "metrics")]
    pub timings: Option<Arc<crate::metrics::WindowTimings>>,
}

/// Manages all open windows and their event channels.
///
/// `WindowManager` is the central registry for windows in the application.
/// It maintains bidirectional mappings between kui's [`WindowId`] and winit's
/// native window identifiers, allowing efficient lookup in both directions.
///
/// # Responsibilities
///
/// - Tracking all open windows
/// - Mapping between kui `WindowId` and winit `WindowId`
/// - Providing event channel access for event routing
/// - Cleaning up when windows are closed
///
/// # Thread Safety
///
/// `WindowManager` is not thread-safe and should only be accessed from
/// the main thread where the winit event loop runs.
pub(crate) struct WindowManager {
    /// Maps kui `WindowId` to window entries.
    windows: FxHashMap<WindowId, WindowEntry>,

    /// Maps winit's native `WindowId` to kui's `WindowId`.
    ///
    /// This reverse mapping is needed because winit events arrive with
    /// winit's `WindowId`, but we need to look up our internal `WindowId`
    /// to route events correctly.
    winit_to_id: FxHashMap<winit::window::WindowId, WindowId>,
}

impl WindowManager {
    /// Creates a new empty window manager.
    pub fn new() -> Self {
        Self {
            windows: FxHashMap::default(),
            winit_to_id: FxHashMap::default(),
        }
    }

    /// Registers a new window with the manager.
    ///
    /// # Arguments
    ///
    /// * `id` - The kui `WindowId` for this window
    /// * `window` - The winit window handle (wrapped in `Arc`)
    /// * `event_tx` - The sender for this window's event channel
    /// * `host_calls` - The window's host-call cell, shared with its UI thread
    pub fn insert(
        &mut self,
        id: WindowId,
        window: Arc<Window>,
        event_tx: WindowEventTx,
        host_calls: Arc<HostCallCell>,
        accessibility_adapter: AccessKitWinitAdapter,
    ) {
        let winit_id = window.id();
        self.windows.insert(
            id,
            WindowEntry {
                window,
                event_tx,
                host_calls,
                accessibility_adapter,
                last_display_info: RefCell::new(None),
                last_frame_interval: Cell::new(None),
                vsync_follower: None,
                wake: None,
                first_present: None,
                geometry_while_held: false,
                #[cfg(feature = "metrics")]
                timings: None,
            },
        );
        self.winit_to_id.insert(winit_id, id);
    }

    /// Returns a reference to the window entry for the given ID.
    pub fn get(&self, id: WindowId) -> Option<&WindowEntry> {
        self.windows.get(&id)
    }

    /// Returns a reference to the window entry for the given winit ID.
    pub fn get_entry_by_winit_id(&self, winit_id: winit::window::WindowId) -> Option<&WindowEntry> {
        let id = self.get_by_winit_id(winit_id)?;
        self.windows.get(&id)
    }

    /// Returns a mutable reference to the window entry for the given ID.
    pub fn get_mut(&mut self, id: WindowId) -> Option<&mut WindowEntry> {
        self.windows.get_mut(&id)
    }

    /// Looks up a kui `WindowId` from a winit native window ID.
    ///
    /// This is primarily used in the event loop to convert winit's
    /// event window IDs to kui's internal IDs.
    pub fn get_by_winit_id(&self, winit_id: winit::window::WindowId) -> Option<WindowId> {
        self.winit_to_id.get(&winit_id).copied()
    }

    /// Removes a window from the manager and returns its entry.
    ///
    /// This removes both the window entry and the winit ID mapping.
    /// The returned entry's event_tx will be dropped, closing the channel
    /// and ending the window's loop on its UI thread.
    pub fn remove(&mut self, id: WindowId) -> Option<WindowEntry> {
        if let Some(entry) = self.windows.remove(&id) {
            self.winit_to_id.remove(&entry.window.id());
            Some(entry)
        } else {
            None
        }
    }

    /// Every registered window's entry, in no particular order.
    pub fn entries(&self) -> impl Iterator<Item = &WindowEntry> {
        self.windows.values()
    }

    /// Returns `true` if there are no windows registered.
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }
}

impl Default for WindowManager {
    fn default() -> Self {
        Self::new()
    }
}
