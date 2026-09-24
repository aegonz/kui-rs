//! Visible cursor overlay for synthetic devtools input.
//!
//! When the devtools channel injects pointer input (hover / click / drag),
//! a small marker is drawn over the live frame at the resolved view-space
//! position so a human watching the window can *see* where the synthetic
//! pointer is. The marker is appended to the frame snapshot by the window
//! task ([`crate::app::window_task`]) after recording, under
//! `feature = "devtools"`; it is never part of the recorded component tree.

use crate::layout::Point;
use crate::render::{Primitive, PrimitiveId};
use crate::style::{Color, Stroke};

/// Radius of the filled pointer dot, in view-space points.
const POINTER_RADIUS: f32 = 6.0;
/// Radius of the click-flash ring, in view-space points.
const RING_RADIUS: f32 = 14.0;
/// Stroke width of the click-flash ring.
const RING_STROKE: f32 = 2.0;
/// Frames the click-flash ring stays visible after a click.
const FLASH_FRAMES: u64 = 6;

/// Reserved primitive id for the pointer dot. Root-scoped with a very high
/// local key so it cannot collide with any real recorded primitive (real
/// keys are dense from zero). The diff IDs need not be perfectly stable —
/// the window task forces full damage on overlay frames — but reserving a
/// fixed id keeps the 1:1 `primitives`/`primitive_ids` invariant honest.
const POINTER_ID: PrimitiveId = PrimitiveId::root(u64::MAX);
/// Reserved primitive id for the click-flash ring.
const RING_ID: PrimitiveId = PrimitiveId::root(u64::MAX - 1);

/// Tracks the synthetic pointer so it can be drawn over the live frame.
#[derive(Debug, Default)]
pub(crate) struct DevtoolsCursor {
    /// Last resolved view-space position, `None` until the first injected
    /// pointer input positions it.
    pos: Option<(f32, f32)>,
    /// `frame_id` at which the last click happened, for a brief flash ring.
    clicked_at_frame: Option<u64>,
}

impl DevtoolsCursor {
    /// Move the synthetic pointer to `(x, y)` without flashing (hover/drag).
    pub(crate) fn moved_to(&mut self, x: f32, y: f32) {
        self.pos = Some((x, y));
    }

    /// Move the synthetic pointer to `(x, y)` and arm the click flash ring,
    /// stamped at `frame_id`.
    pub(crate) fn clicked_at(&mut self, x: f32, y: f32, frame_id: u64) {
        self.pos = Some((x, y));
        self.clicked_at_frame = Some(frame_id);
    }

    /// Overlay primitives (+ reserved ids) to append to the current frame.
    /// Returns empty if no synthetic pointer has been positioned yet.
    pub(crate) fn primitives(&self, current_frame_id: u64) -> Vec<(Primitive, PrimitiveId)> {
        let Some((x, y)) = self.pos else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // A click flash ring for a few frames after a click — drawn first so
        // the solid pointer dot sits on top of it.
        if let Some(clicked) = self.clicked_at_frame
            && current_frame_id.wrapping_sub(clicked) < FLASH_FRAMES
        {
            out.push((click_ring(x, y), RING_ID));
        }
        // A filled dot (pointer) — bright magenta, semi-opaque.
        out.push((pointer_dot(x, y), POINTER_ID));
        out
    }
}

/// Bright, semi-opaque magenta dot marking the synthetic pointer.
fn pointer_dot(x: f32, y: f32) -> Primitive {
    Primitive::filled_circle(
        Point::new(x, y),
        POINTER_RADIUS,
        Color::rgba(255, 0, 255, 220),
    )
}

/// Translucent magenta ring flashed briefly at the click position.
fn click_ring(x: f32, y: f32) -> Primitive {
    Primitive::Circle(
        crate::render::CirclePrimitive::circle(Point::new(x, y), RING_RADIUS)
            .stroke(Stroke::new(Color::rgba(255, 0, 255, 180), RING_STROKE)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_primitives_until_positioned() {
        let cursor = DevtoolsCursor::default();
        assert!(cursor.primitives(0).is_empty());
    }

    #[test]
    fn hover_emits_only_the_dot() {
        let mut cursor = DevtoolsCursor::default();
        cursor.moved_to(100.0, 200.0);
        let prims = cursor.primitives(0);
        assert_eq!(prims.len(), 1, "hover draws the pointer dot, no ring");
        assert_eq!(prims[0].1, POINTER_ID);
    }

    #[test]
    fn click_emits_ring_then_expires() {
        let mut cursor = DevtoolsCursor::default();
        cursor.clicked_at(50.0, 60.0, 10);
        // On the click frame: ring + dot.
        let on_click = cursor.primitives(10);
        assert_eq!(on_click.len(), 2);
        assert_eq!(on_click[0].1, RING_ID);
        assert_eq!(on_click[1].1, POINTER_ID);
        // Just before expiry: still flashing.
        assert_eq!(cursor.primitives(10 + FLASH_FRAMES - 1).len(), 2);
        // At/after expiry: ring gone, dot remains.
        assert_eq!(cursor.primitives(10 + FLASH_FRAMES).len(), 1);
    }
}
