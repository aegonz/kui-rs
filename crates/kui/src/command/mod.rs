//! Keyboard command resolution and registration.
//!
//! - [`resolver`] (private): tree-walking resolver that scores candidate
//!   keyboard commands by focus path, scene, and modal scope. Internal to the
//!   framework's keyboard dispatch.
//! - [`CommandRegistry`]: app-level registry mapping a [`Command`] id to a
//!   handler closure plus a user-visible [`CommandDescriptor`]. Used by
//!   command palettes, menus, toolbars, and any other surface that wants to
//!   invoke commands by id rather than dispatching synthetic events.
//!
//! The registry is exposed through
//! [`crate::component::ComponentServices`] so component code reaches it via
//! `cx.services().command_registry()`.

mod binding;
mod registry;
mod resolver;

pub use binding::{
    Command, CommandBinding, CommandDescriptor, CommandDiagnostic, CommandModalPolicy,
    CommandScope, CommandSnapshot, CommandState, Shortcut, ShortcutKey,
};
#[allow(unused_imports)]
pub use registry::{CommandRegistry, RegisteredCommand};
pub(crate) use resolver::*;
