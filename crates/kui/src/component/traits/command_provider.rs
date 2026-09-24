//! `CommandProvider` capability trait — split off from [`Element`].
//!
//! Keyboard commands and scene scoping are an opt-in capability. Most elements
//! never declare commands or define a scene boundary, so the methods do not
//! belong on the [`Element`](super::Element) trait surface.
//!
//! Elements that participate in command resolution implement `CommandProvider`
//! and return `Some(self)` from
//! [`Element::as_command_provider`](super::Element::as_command_provider) /
//! [`Element::as_command_provider_mut`](super::Element::as_command_provider_mut).
//!
//! The framework keeps calling `element.collect_keyboard_commands(..)`,
//! `element.on_command(..)`, `element.scene_scope_id()` and
//! `element.scene_activation_id()` on `dyn AnyElement`; those methods delegate
//! through the projection so call sites stay unchanged.

use crate::input::{Command, CommandBinding};
use crate::layout::Rect;
use crate::scene::SceneId;

use super::events::{CommandContext, EventOutcome};

/// Keyboard command and scene-scoping surface for an element.
///
/// Implement this trait on elements that:
/// - Declare keyboard command bindings (`collect_keyboard_commands`)
/// - Handle resolved commands (`on_command`)
/// - Define a scene scope or activation boundary (`scene_scope_id`,
///   `scene_activation_id`)
pub trait CommandProvider: Send + 'static {
    /// Collect keyboard commands declared by this element.
    ///
    /// The command resolver traverses the mounted element tree, scores
    /// matching commands by scope, focus path, active modal state, and
    /// declaration position, then dispatches the winning command through
    /// [`on_command`](Self::on_command).
    #[inline]
    fn collect_keyboard_commands(&self, _commands: &mut Vec<CommandBinding>) {}

    /// Handle a resolved keyboard command.
    ///
    /// Default returns `EventOutcome::ignored()`.
    #[inline]
    fn on_command(
        &mut self,
        _command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// This element's explicit scene scope id, if it starts a scene.
    ///
    /// A scene scope acts as a command-resolution boundary: commands declared
    /// outside the scope are invisible to elements inside, and vice versa.
    #[inline]
    fn scene_scope_id(&self) -> Option<SceneId> {
        None
    }

    /// This element's explicit scene activation id, if any.
    ///
    /// Activation id marks the active scene within a parent's scene-scope
    /// children — only the active scene's commands resolve.
    #[inline]
    fn scene_activation_id(&self) -> Option<SceneId> {
        None
    }
}
