//! Press-session handling for [`ButtonElement`].

use crate::interaction::{SessionCtx, SessionEndReason, SessionHandler};

use super::ButtonElement;

/// Marker session handler for a button press.
///
/// Button state (pressed binding, on_click callback, disabled flag)
/// lives on [`ButtonElement`]; the handler resolves the holder live each
/// callback and delegates via [`ButtonElement::handle_press_release`].
/// If the holder is replaced mid-press, `holder_mut` returns `None` and
/// the session ends without firing the click — matching DOM
/// "lostpointercapture" semantics.
#[derive(Debug, Default)]
pub(super) struct ButtonPressHandler;

impl SessionHandler for ButtonPressHandler {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {
        // Button preserves visual `pressed` while the cursor drags away
        // from the bounds — only release clears it. Nothing to do per
        // move.
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let cursor = ctx.cursor();
        if let Some((button, bounds)) = ctx.holder_mut::<ButtonElement>() {
            // Only an unclaimed pointer-up is an activation. Claimed release,
            // blur, displacement, and handler-requested termination are all
            // cancellation/ownership boundaries and therefore cleanup-only.
            if matches!(reason, SessionEndReason::PointerUp) {
                button.handle_press_release(cursor, bounds);
            } else {
                button.pressed.set(false);
            }
        }
    }
}
