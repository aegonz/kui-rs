//! The events the main thread hands a window's frame thread, and the
//! queues that carry them.
//!
//! ```text
//! ┌───────────────────────────────────────────┐
//! │             Main thread (winit)            │
//! │  ┌─────────┐   ┌─────────┐   ┌─────────┐  │
//! │  │Window 1 │   │Window 2 │   │Window 3 │  │
//! │  └────┬────┘   └────┬────┘   └────┬────┘  │
//! │       ▼             ▼             ▼        │
//! │  ┌─────────┐   ┌─────────┐   ┌─────────┐  │
//! │  │Channel 1│   │Channel 2│   │Channel 3│  │
//! └──┴────┬────┴───┴────┬────┴───┴────┬────┴──┘
//!         ▼             ▼             ▼
//!    ┌─────────┐   ┌─────────┐   ┌─────────┐
//!    │ frame   │   │ frame   │   │ frame   │
//!    │ thread  │   │ thread  │   │ thread  │
//!    └─────────┘   └─────────┘   └─────────┘
//!     one std::thread per window (`WindowLoop`)
//! ```
//!
//! Per-window events ([`WindowEvent`]): input (pointer, keys, wheel and
//! gesture sequences), geometry, occlusion, the OS color scheme, the
//! window's background and its display's frame interval. Each window has
//! its own bounded channel, so a window's events need no window id. A send
//! wakes the window's frame loop through its waker; a replaceable event
//! (a pointer move, a resize) replaces the queued one instead of taking a
//! second slot, and the loop's drain coalesces what is left before a frame.
//!
//! The host's own commands to the main thread go through the wake queue
//! ([`wake_queue`]), which wakes the winit host through its event-loop
//! proxy.

pub mod channel;
pub mod coalescing;
pub mod wake_queue;

pub use channel::MOMENTUM_PHASE_HANDOFF_WINDOW;
pub use channel::{
    PointerMomentumEvent, PointerMomentumPhase, QueueWaker, TryRecvError, TrySendError,
    WheelSequenceEvent, WheelSequenceId, WheelSequenceKind, WindowEvent, WindowEventRx,
    WindowEventTx, WindowGeometry, create_window_channel,
};
pub use coalescing::{CoalescedWindowEventDrain, EventDrainStats};
