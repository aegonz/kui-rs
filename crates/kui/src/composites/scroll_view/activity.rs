//! Scroll-position activity state machine.
//!
//! At most one [`ScrollActivity`] variant is active at a time. Switching
//! to a new activity tears down the previous one via
//! [`super::ScrollViewElement::set_activity`] — that's the single
//! transition point and the reason this exists.
//!
//! ## Why
//!
//! Without this layer the scroll view had two independent state
//! machines that both wrote `scroll_offset` on the same frame:
//!
//! 1. `MomentumState` (kinetic decay, spring-back, programmatic
//!    `animate_to`).
//! 2. `ScrollbarPendingAction::SetFraction` (drag from the scrollbar
//!    thumb).
//!
//! The order of operations in `layout()` — apply pending action first,
//! then tick momentum — meant momentum would overwrite a successful
//! drag the moment the user grabbed the thumb mid-inertia. Pressing
//! the thumb without moving was completely ignored. This mirrors
//! Flutter's `ScrollActivity` model.
//!
//! ## Variants
//!
//! KUI's `MomentumState` already encapsulates Ballistic + Driven +
//! SpringBack as one engine, so the enum stays small: only the user
//! drag needs its own variant.

use crate::layout::Axis;

/// Who currently owns the scroll offset's transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollActivity {
    /// Settled. No offset writes per frame.
    Idle,
    /// User is holding the scrollbar thumb. `MomentumState` is
    /// suspended; offset updates come from
    /// `ScrollbarPendingAction::SetFraction`. Entered on thumb press —
    /// even before any move.
    ScrollbarDrag {
        /// Which axis the drag is on. Mirrored into shared state so
        /// the scrollbar element knows to render the active thumb
        /// color.
        axis: Axis,
    },
    /// `MomentumState` owns the offset: decaying inertia, spring-back,
    /// or programmatic `animate_to`. Settles back to [`Self::Idle`]
    /// when momentum quiesces.
    Ballistic,
}

impl ScrollActivity {
    /// Whether the user is actively dragging the scrollbar.
    #[inline]
    pub(super) const fn is_user_drag(self) -> bool {
        matches!(self, Self::ScrollbarDrag { .. })
    }

    /// Whether momentum is allowed to advance the offset. Only false
    /// during scrollbar drag (the user's input takes precedence).
    #[inline]
    pub(super) const fn allows_momentum(self) -> bool {
        !self.is_user_drag()
    }
}
