//! Input handling and event types.
//!
//! This module provides platform-independent types for handling user input
//! from various devices. Currently supports:
//!
//! - **Mouse**: Cursor movement, buttons, scroll wheel
//! - **Keyboard**: Key press/release, text input, modifiers
//!
//! # Future Plans
//!
//! - Touch input (for tablet support)
//! - Gamepad input (optional)
//!
//! # Architecture
//!
//! Input events flow from the OS through winit to kui's event system:
//!
//! ```text
//! OS Events ──> winit ──> kui event loop ──> WindowEvent ──> window task
//! ```
//!
//! The conversion from winit types to kui types happens in the event loop,
//! providing a stable API that's independent of the windowing backend.
//!
//! # Pointer Example
//!
//! ```ignore
//! use kui::component::InputEvent;
//! use kui::MouseButton;
//!
//! fn handle_pointer_event(event: InputEvent) {
//!     match event {
//!         InputEvent::MouseButton { button: MouseButton::Left, pressed: true, .. } => {
//!             println!("Left click!");
//!         }
//!         InputEvent::MouseMoved { x, y, .. } => {
//!             println!("Cursor at ({}, {})", x, y);
//!         }
//!         _ => {}
//!     }
//! }
//! ```
//!
//! # Keyboard Example
//!
//! ```ignore
//! use kui::{KeyboardEvent, Key, NamedKey, Modifiers};
//!
//! fn handle_keyboard_event(event: KeyboardEvent) {
//!     match event {
//!         KeyboardEvent::Pressed { key, modifiers, text, .. } => {
//!             // Handle shortcuts
//!             if modifiers.command_or_control() {
//!                 if let Key::Character('s') = key {
//!                     println!("Save!");
//!                 }
//!             }
//!             // Handle text input
//!             if let Some(t) = text {
//!                 println!("Typed: {}", t);
//!             }
//!         }
//!         _ => {}
//!     }
//! }
//! ```

mod cursor;
mod keyboard;
mod mouse;
mod scroll_input;

pub use cursor::CursorStyle;
pub use keyboard::{
    Command, CommandBinding, CommandDescriptor, CommandDiagnostic, CommandModalPolicy,
    CommandScope, CommandSnapshot, CommandState, Key, KeyboardEvent, Modifiers, NamedKey,
    PhysicalKey, PhysicalKeyCode, Shortcut, ShortcutKey,
};
pub use mouse::{MouseButton, ScrollDelta, TouchPhase};
pub(crate) use scroll_input::{PreciseDeltaBank, can_consume_offset_delta};
pub use scroll_input::{ScrollInput, ScrollSource};
