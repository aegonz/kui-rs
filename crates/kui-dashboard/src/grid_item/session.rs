//! `PointerSession` handlers for drag and resize gestures on a `GridItem`.
//!
//! The handler stores per-gesture payload (start mouse position, resize
//! edge); the `GridItemElement`, resolved live each callback via
//! `holder_mut`, stores the persisted gesture state (`drag_state`,
//! `resize_state`, `preview_rect`, callback bindings).
//!
//! Lifecycle:
//! 1. `EditOverlayElement` / `ResizeHandleElement` submit a session on
//!    mouse press; the dispatcher promotes it after the handler returns.
//! 2. Subsequent `MouseMoved` events route through `on_move`, which
//!    resolves the holder and updates the preview rect.
//! 3. On matching pointer-up the dispatcher invokes `on_end`, which commits
//!    through the element's `commit_drag` / `commit_resize` helper.

use kui::component::EventInvalidation;
use kui::input::CursorStyle;
use kui::interaction::{PointerSession, SessionCtx, SessionEndReason, SessionHandler};
use kui::layout::Point;

use super::{DragState, GridItemElement, ResizeEdge, ResizeState};

/// `true` when an end reason represents a deliberate finish that should
/// commit the gesture. Pointer-up is the canonical commit; a
/// `HandlerRequested` end is the handler deliberately finishing itself.
/// Cleanup-only release, window blur, and host cancellation revert:
/// committing a half-finished drag on a
/// focus loss would teleport the widget (audit J7c).
fn should_commit(reason: SessionEndReason) -> bool {
    matches!(
        reason,
        SessionEndReason::PointerUp | SessionEndReason::HandlerRequested
    )
}

/// Per-pointer drag session driving a `GridItemElement`.
pub(super) struct DragSessionHandler {
    /// Mouse position at session start. Used as the anchor for all
    /// subsequent move math.
    pub(super) start_mouse: Point,
}

impl SessionHandler for DragSessionHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        let start = self.start_mouse;
        let Some((item, _bounds)) = ctx.holder_mut::<GridItemElement>() else {
            return;
        };
        // First move initializes gesture state; the chrome element can't
        // borrow the holder synchronously when it submits the session,
        // so deferring the snapshot to the first handler call is the
        // simplest correct path.
        if item.drag_state() == DragState::Idle {
            item.begin_drag(start);
        }
        if item.apply_drag_move(cursor) {
            ctx.invalidate(EventInvalidation::PAINT);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let Some((item, _bounds)) = ctx.holder_mut::<GridItemElement>() else {
            return;
        };
        if should_commit(reason) {
            item.commit_drag();
        } else {
            item.revert_drag();
        }
        ctx.invalidate(EventInvalidation::PAINT);
    }
}

/// Per-pointer resize session driving a `GridItemElement`.
pub(super) struct ResizeSessionHandler {
    pub(super) start_mouse: Point,
    pub(super) edge: ResizeEdge,
}

impl SessionHandler for ResizeSessionHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        let start = self.start_mouse;
        let edge = self.edge;
        let Some((item, _bounds)) = ctx.holder_mut::<GridItemElement>() else {
            return;
        };
        if item.resize_state() == ResizeState::Idle {
            item.begin_resize(edge, start);
        }
        if item.apply_resize_move(cursor) {
            ctx.invalidate(EventInvalidation::PAINT);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let Some((item, _bounds)) = ctx.holder_mut::<GridItemElement>() else {
            return;
        };
        if should_commit(reason) {
            item.commit_resize();
        } else {
            item.revert_resize();
        }
        ctx.invalidate(EventInvalidation::PAINT);
    }
}

/// Build a drag session targeting `holder` and starting at `start`.
pub(super) fn drag_session(holder: kui::interaction::ElementId, start: Point) -> PointerSession {
    PointerSession::exclusive(
        kui::gesture::PointerId::mouse_button(kui::input::MouseButton::Left),
        holder,
        start,
        Box::new(DragSessionHandler { start_mouse: start }),
    )
    .with_cursor_lock(CursorStyle::Move)
}

/// Build a resize session targeting `holder`, starting at `start`, for
/// the SE handle (currently the only supported handle edge).
pub(super) fn resize_session(
    holder: kui::interaction::ElementId,
    start: Point,
    edge: ResizeEdge,
) -> PointerSession {
    PointerSession::exclusive(
        kui::gesture::PointerId::mouse_button(kui::input::MouseButton::Left),
        holder,
        start,
        Box::new(ResizeSessionHandler {
            start_mouse: start,
            edge,
        }),
    )
    .with_cursor_lock(edge.to_cursor_style())
}
