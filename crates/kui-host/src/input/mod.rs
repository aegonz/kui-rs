//! The input vocabulary a window delivers: keys and modifiers, mouse
//! buttons and scroll deltas, cursor styles, and the input, pointer-signal
//! and pointer-gesture events with their timestamps.

pub mod cursor;
pub mod event;
pub mod keyboard;
pub mod mouse;
pub mod scroll_input;

pub use cursor::CursorStyle;
pub use event::{
    EventTimestamp, FocusReason, InputEvent, PointerGestureEvent, PointerGesturePhase,
    PointerSignalEvent,
};
pub use keyboard::{Key, KeyboardEvent, Modifiers, NamedKey, PhysicalKey, PhysicalKeyCode};
pub use mouse::{MouseButton, ScrollDelta, TouchPhase};
