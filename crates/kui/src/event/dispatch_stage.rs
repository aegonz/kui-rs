//! Framework event dispatch contract.
//!
//! Sibling of `event::channel` (cross-thread channels) and
//! `event::coalescing` (per-window batching). This module documents the
//! in-window dispatch contract: how translated platform input moves
//! through KUI routing, command resolution, interaction state, and
//! render scheduling. Used as an audit anchor — the enum's variants
//! and [`DISPATCH_ORDER`] are the canonical pipeline that the runtime
//! implementation in `view_host/container/event_dispatch/` follows.
//!
//! The stable pipeline is:
//!
//! 1. Platform event translation (`app::event_loop`)
//! 2. Per-window queueing and coalescing (`event::channel`, `event::coalescing`)
//! 3. Window focus gate and host pointer-entry reset
//! 4. Modal gate
//! 5. Command resolution
//! 6. Tab traversal
//! 7. Raw focused keyboard input
//! 8. Gesture routing
//! 9. Pointer capture routing
//! 10. Hover synthesis
//! 11. Hit-test dispatch
//! 12. Accessibility action routing
//! 13. Structured outcome application
//! 14. Invalidation, layout, and render scheduling

/// Code-owned dispatch stages in their native routing order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventDispatchStage {
    /// Convert backend-specific events into KUI input events.
    PlatformTranslation,
    /// Move events through the per-window channel and coalescing boundary.
    WindowQueue,
    /// Gate keyboard input while the OS window is unfocused.
    WindowFocusGate,
    /// Clear stale pointer-derived state on host/window re-entry.
    HostPointerEntry,
    /// Let blocking modal presentation own dismissal and trapping policy.
    ModalGate,
    /// Resolve native-style commands before raw focused input.
    CommandResolution,
    /// Move semantic focus through the active focus scope.
    TabTraversal,
    /// Deliver unclaimed keyboard input to the focused element.
    FocusedKeyboardInput,
    /// Recognize and dispatch gestures before raw pointer fallback.
    GestureRouting,
    /// Route pointer events directly to the capture owner.
    PointerCapture,
    /// Synthesize element pointer enter/leave and hover state.
    HoverSynthesis,
    /// Dispatch pointer events through hit-tested element paths.
    HitTestDispatch,
    /// Map accessibility operations into focus, command, or text-input paths.
    AccessibilityAction,
    /// Apply [`EventOutcome`](crate::component::EventOutcome) side effects.
    OutcomeApplication,
    /// Schedule rebuild, layout, redraw, and cursor updates.
    RenderScheduling,
}

/// Canonical dispatch order.
pub const DISPATCH_ORDER: &[EventDispatchStage] = &[
    EventDispatchStage::PlatformTranslation,
    EventDispatchStage::WindowQueue,
    EventDispatchStage::WindowFocusGate,
    EventDispatchStage::HostPointerEntry,
    EventDispatchStage::ModalGate,
    EventDispatchStage::CommandResolution,
    EventDispatchStage::TabTraversal,
    EventDispatchStage::FocusedKeyboardInput,
    EventDispatchStage::GestureRouting,
    EventDispatchStage::PointerCapture,
    EventDispatchStage::HoverSynthesis,
    EventDispatchStage::HitTestDispatch,
    EventDispatchStage::AccessibilityAction,
    EventDispatchStage::OutcomeApplication,
    EventDispatchStage::RenderScheduling,
];

#[cfg(test)]
mod tests {
    use super::{DISPATCH_ORDER, EventDispatchStage};

    #[test]
    fn dispatch_order_keeps_commands_before_tab_and_raw_keyboard() {
        let command = DISPATCH_ORDER
            .iter()
            .position(|stage| *stage == EventDispatchStage::CommandResolution)
            .expect("command stage");
        let tab = DISPATCH_ORDER
            .iter()
            .position(|stage| *stage == EventDispatchStage::TabTraversal)
            .expect("tab stage");
        let focused = DISPATCH_ORDER
            .iter()
            .position(|stage| *stage == EventDispatchStage::FocusedKeyboardInput)
            .expect("focused keyboard stage");

        assert!(command < tab);
        assert!(tab < focused);
    }

    #[test]
    fn dispatch_order_keeps_host_entry_before_hover_synthesis() {
        let host = DISPATCH_ORDER
            .iter()
            .position(|stage| *stage == EventDispatchStage::HostPointerEntry)
            .expect("host entry stage");
        let hover = DISPATCH_ORDER
            .iter()
            .position(|stage| *stage == EventDispatchStage::HoverSynthesis)
            .expect("hover stage");

        assert!(host < hover);
    }
}
