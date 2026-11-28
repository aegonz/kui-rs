//! The tile frame: a clipped segment root that picks its content's tier
//! from the box the grid gives it, in the frame where the box changes.
//!
//! ```text
//! TileFrame<A>          segment root: rows [lift: Affine, clip: Clip]
//! ├─ Grip<A>            the header strip (Tiles::header), when the kind has one
//! ├─ content            TileContent<A> (Tiles::view), in a Scroll for a scrolling kind
//! └─ Handle × ≤3        E, S, SE strips: mounted, inert until resize lands
//! ```

mod body;
mod grip;
mod handles;
mod overflow;
mod tiers;

use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Rd, StateId, lane};
use kui_records::KindId;
use kui_widgets::{Component, Look, Part, ScrollState, Ui, Widget, chassis_inset};

use crate::kinds;
use crate::tile::{TileId, TileKind};
use crate::tiles::{TileAt, Tiles};

pub use body::TileFrameBody;
pub use grip::GripBody;
pub use handles::HandleBody;
pub use tiers::{TierAxis, Tiers, Unit};

pub(crate) use grip::Grip;
pub(crate) use handles::{Edge, Handle};

/// The frame's rows: the lift (identity until a drag lifts the tile) and
/// the clip under it, which its children draw in.
pub(crate) const LIFT: u8 = 0;
pub(crate) const CLIP: u8 = 1;

/// The children's keys in the frame.
pub(crate) const GRIP_KEY: u64 = 1;
pub(crate) const CONTENT_KEY: u64 = 2;
pub(crate) const HANDLE_KEY: u64 = 3;

/// A resize handle's thickness, in points.
pub(crate) const HANDLE: f32 = 6.0;

/// The chassis's quads at most, at rest (Raised) or lifted (Float): a lift
/// repaints once and never grows the node's records.
const CHASSIS_CAP: u32 = if Part::Raised.cap() > Part::Float.cap() {
    Part::Raised.cap()
} else {
    Part::Float.cap()
};

/// A tile in the grid: its props are the app's tiles, its id and kind,
/// and a scrolling kind's scroll state.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct TileFrame<A> {
    pub(crate) tiles: A,
    pub(crate) id: TileId,
    pub(crate) kind: TileKind,
    pub(crate) scroll: Option<StateId<ScrollState>>,
}

impl<A: Tiles> Widget for TileFrame<A> {
    type Body = TileFrameBody<A>;

    fn spec(&self) -> MountSpec {
        // POINTER: the chassis is an opaque surface, so nothing under it
        // takes a hit through it.
        MountSpec {
            flags: NodeFlags::POINTER,
            reserve: RecordReserve::NONE.records(KindId::Quad, CHASSIS_CAP),
            rows: 2,
            ..MountSpec::new(kinds::FRAME)
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(CLIP)
        }
    }

    fn make() -> TileFrameBody<A> {
        TileFrameBody::new()
    }
}

/// A tile's content: the app's view at its tier, as a component of its
/// own, so the app's reads build it again and not the frame, and a frame
/// whose tier holds builds nothing in it.
#[derive(PartialEq)]
pub(crate) struct TileContent<A> {
    pub(crate) tiles: A,
    pub(crate) at: TileAt,
}

impl<A: Tiles> Component for TileContent<A> {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        self.tiles.view(self.at, rd, ui);
    }
}

/// The chassis's inset: what it holds sits inside its rim and corners.
pub(crate) fn inset<L: lane::Lane>(rd: &Rd<'_, L>, look: Look) -> f32 {
    chassis_inset(look.recipe(rd, Part::Raised, kui_widgets::Finish::Neutral))
}

/// A frame's boxes in its own points: `[x, y, width, height]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Boxes {
    /// Inside the chassis's rim and corners: the clip box, as
    /// `[x0, y0, x1, y1]`.
    pub(crate) clip: [f32; 4],
    pub(crate) header: [f32; 4],
    pub(crate) content: [f32; 4],
    pub(crate) e: [f32; 4],
    pub(crate) s: [f32; 4],
    pub(crate) se: [f32; 4],
}

impl Boxes {
    /// The boxes of a frame `width` by `height` points at `scale`, with
    /// the chassis inset `inset` and a header `header` points tall, each
    /// taken to whole device pixels (the grid puts the frame on them, so
    /// its content and clip edges land on them too); none is negative.
    pub(crate) fn new(width: f32, height: f32, inset: f32, header: f32, scale: f32) -> Self {
        let width = width.max(0.0);
        let height = height.max(0.0);
        let x0 = snap_up(inset, scale).clamp(0.0, 0.5 * width);
        let y0 = snap_up(inset, scale).clamp(0.0, 0.5 * height);
        let (x1, y1) = (width - x0, height - y0);
        let (w, h) = (x1 - x0, y1 - y0);
        let header = snap(header, scale).clamp(0.0, h);
        let t = snap(HANDLE, scale).min(w).min(h);
        Self {
            clip: [x0, y0, x1, y1],
            header: [x0, y0, w, header],
            content: [x0, y0 + header, w, h - header],
            e: [x1 - t, y0, t, h - t],
            s: [x0, y1 - t, w - t, t],
            se: [x1 - t, y1 - t, t, t],
        }
    }
}

/// `points` up to whole device pixels at `scale`, so an inset still clears
/// the rim and corners it was made for (a hair over a whole pixel, float
/// error, stays on it): unchanged at a scale that is not a positive number.
fn snap_up(points: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        ((points * scale) - 1.0e-3).ceil() / scale
    } else {
        points
    }
}

/// `points` on whole device pixels at `scale`: unchanged at a scale that
/// is not a positive number.
fn snap(points: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        (points * scale).round() / scale
    } else {
        points
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boxes_sit_inside_the_chassis() {
        let boxes = Boxes::new(200.0, 120.0, 4.0, 24.0, 1.0);
        assert_eq!(boxes.clip, [4.0, 4.0, 196.0, 116.0]);
        assert_eq!(boxes.header, [4.0, 4.0, 192.0, 24.0]);
        assert_eq!(boxes.content, [4.0, 28.0, 192.0, 88.0]);
        assert_eq!(boxes.e, [190.0, 4.0, 6.0, 106.0]);
        assert_eq!(boxes.s, [4.0, 110.0, 186.0, 6.0]);
        assert_eq!(boxes.se, [190.0, 110.0, 6.0, 6.0]);
        // Nothing negative, however small the frame.
        let tiny = Boxes::new(3.0, 0.0, 4.0, 24.0, 1.0);
        for b in [tiny.header, tiny.content, tiny.e, tiny.s, tiny.se] {
            assert!(b.iter().all(|v| *v >= 0.0), "{tiny:?}");
        }
        assert_eq!(tiny.clip, [1.5, 0.0, 1.5, 0.0]);
        // At 1.5, 5 points is 7.5 pixels: 8, and 25 is 38. The handles'
        // 6 points are 9 pixels whole.
        let snapped = Boxes::new(200.0, 120.0, 5.0, 25.0, 1.5);
        assert_eq!(snapped.clip[0] * 1.5, 8.0);
        assert_eq!(snapped.header[3] * 1.5, 38.0);
        assert_eq!(snapped.e[2], 6.0);
        // The inset goes up, never down: at 1.25, 5 points is 6.25 pixels,
        // 7 (5.6 points; the nearest, 6, would cut into the rim), while
        // 4.8 points is 6 pixels, with the float error kept on it.
        let up = Boxes::new(200.0, 120.0, 5.0, 24.0, 1.25);
        assert_eq!(up.clip[0] * 1.25, 7.0);
        assert_eq!(up.clip[1] * 1.25, 7.0);
        assert!(up.clip[0] >= 5.0);
        assert_eq!(
            Boxes::new(200.0, 120.0, 4.8, 24.0, 1.25).clip[0] * 1.25,
            6.0
        );
        // A scale that is not a number snaps nothing.
        assert_eq!(Boxes::new(200.0, 120.0, 5.0, 25.0, f32::NAN).clip[0], 5.0);
    }
}
