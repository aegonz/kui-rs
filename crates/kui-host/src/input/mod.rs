//! The input vocabulary a window delivers.
//!
//! Keys and modifiers, mouse buttons and scroll deltas, cursor styles, the
//! input, pointer-signal and pointer-gesture events with their timestamps,
//! and the text system's input.

pub mod cursor;
pub mod event;
pub mod keyboard;
pub mod mouse;
pub mod text;

pub use cursor::CursorStyle;
pub use event::{
    EventTimestamp, FocusLossCause, InputEvent, PointerGestureEvent, PointerSignalEvent,
};
pub use keyboard::{
    Key, KeyText, KeyboardEvent, Modifiers, NamedKey, PhysicalKey, PhysicalKeyCode,
};
pub use mouse::{MouseButton, ScrollDelta, TouchPhase};
pub use text::{ImeReplace, KeyNote, KeyNotes, KeyTime, TextEntry, TextFrom, TextInputEvent};
