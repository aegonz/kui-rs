//! The tile frame's lanes.

use std::cell::Cell;
use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::phase::{Body, BuildCx, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, lane};
use kui_records::{RowIndex, RowKind, RowLocal};
use kui_widgets::{Finish, Lay, Part, PartDraw, State, Ui, WidgetProps, paint_part};

use super::overflow::content_constraints;
use super::{
    Boxes, CLIP, CONTENT_KEY, Edge, GRIP_KEY, Grip, HANDLE_KEY, Handle, LIFT, TileContent,
    TileFrame, inset,
};
use crate::tiles::{Overflow, Tier, TileAt, Tiles};

/// A tile frame's body.
///
/// - **Measure** picks the tier the box it is given reaches. When that is
///   not the tier its content was named at, it asks for its own Build in
///   this frame ([`MeasureCx::request_build`]); granted, it keeps the
///   tier for that Build and skips the content, whose old tier is about
///   to go. Otherwise it measures the header, the content (as its kind's
///   [`Overflow`] says) and the handles in their boxes.
/// - **Build** never reads its constraints, so a resize builds nothing
///   here. It names nothing until a tier is known; then the grip, the
///   content at that tier, and the handles. A granted ask's Measure runs
///   right after it, so the content is measured once, at the tier it
///   paints with, before anything paints.
/// - **Place** puts each child in its box and keeps the clip box.
/// - **Paint** draws the chassis in the lift row, and asks for Props when
///   the clip box changed.
/// - **Props** writes the lift row and the clip row, each only when it
///   changed (or on a full pass).
pub struct TileFrameBody<A> {
    /// The tier the content was named at; `None` before the first.
    built: Option<Tier>,
    /// The tier a granted Measure keeps for the Build it asked for.
    want: Cell<Option<Tier>>,
    /// What the last Build named: a grip, the content, and which handles.
    named: Named,
    /// The clip box Place last laid out, `[x0, y0, x1, y1]`.
    clip: [f32; 4],
    /// What Props last wrote: the lift row's parent and the clip row's
    /// box, which decide both rows (`None` before the first Props).
    written: Option<Written>,
    tiles: PhantomData<fn() -> A>,
}

/// What decides the rows a frame writes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Written {
    /// The lift row's parent: the frame's origin row.
    origin: Option<RowIndex>,
    /// The clip row's box: [`clip_params`] of the clip box.
    clip: [f32; 4],
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Named {
    grip: bool,
    content: bool,
    handles: [bool; 3],
}

impl<A> TileFrameBody<A> {
    pub(crate) const fn new() -> Self {
        Self {
            built: None,
            want: Cell::new(None),
            named: Named {
                grip: false,
                content: false,
                handles: [false; 3],
            },
            clip: [0.0; 4],
            written: None,
            tiles: PhantomData,
        }
    }

    /// The tier the content was last named at; `None` before the first.
    #[must_use]
    pub const fn tier(&self) -> Option<Tier> {
        self.built
    }
}

impl<A: Tiles> Body for TileFrameBody<A> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if let Some(want) = self.want.get_mut().take() {
            self.built = Some(want);
        }
        let frame = rd.widget::<TileFrame<A>>();
        let mut ui = Ui::with_reader(cx.kids(), rd, frame.look);
        self.named = Named::default();
        let (Some(tier), Some(sizing)) = (self.built, frame.tiles.sizing(frame.kind)) else {
            return;
        };
        let at = TileAt {
            id: frame.id,
            kind: frame.kind,
            tier,
        };
        if sizing.header() > 0.0 {
            ui.add(
                Grip {
                    tiles: frame.tiles,
                    at,
                }
                .key(GRIP_KEY),
            );
            self.named.grip = true;
        }
        let content = TileContent {
            tiles: frame.tiles,
            at,
        };
        match (sizing.overflow(), frame.scroll) {
            (Overflow::Scroll(axes), Some(state)) => {
                ui.build()
                    .scroll(state)
                    .axes(axes)
                    .scrollbar(true)
                    .key(CONTENT_KEY)
                    .show(|ui| {
                        ui.add(content);
                    });
            }
            _ => {
                ui.add(content.key(CONTENT_KEY));
            }
        }
        self.named.content = true;
        for (i, edge) in Edge::ALL.into_iter().enumerate() {
            if sizing.handles().contains(edge.handle()) {
                ui.add(Handle(edge).key(HANDLE_KEY + i as u64));
                self.named.handles[i] = true;
            }
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let frame = rd.widget::<TileFrame<A>>();
        let c = cx.constraints();
        let size = Size::new(
            fill(c.min.width, c.max.width),
            fill(c.min.height, c.max.height),
        );
        let Some(sizing) = frame.tiles.sizing(frame.kind) else {
            return size;
        };
        let tier = sizing.tiers().pick(size, cx.scale(), self.built);
        // Ask first: only a granted ask skips the content, which its Build
        // is about to replace. A refused one (a dry query, the last round,
        // a third Build) measures the content as it is named now.
        if self.built != Some(tier) && cx.request_build() {
            self.want.set(Some(tier));
            return size;
        }
        let inset = inset(rd, frame.look);
        let boxes = Boxes::new(size.width, size.height, inset, sizing.header(), cx.scale());
        let mut next = cx.first_child();
        let mut measure = |cx: &mut MeasureCx<'_>, c: Constraints| {
            if let Some(child) = next {
                next = cx.next_sibling(child);
                let _ = cx.measure(child, c);
            }
        };
        if self.named.grip {
            measure(cx, Constraints::tight(box_size(boxes.header)));
        }
        if self.named.content {
            let content = box_size(boxes.content);
            measure(cx, content_constraints(sizing.overflow(), content));
        }
        for (i, rect) in [boxes.e, boxes.s, boxes.se].into_iter().enumerate() {
            if self.named.handles[i] {
                measure(cx, Constraints::tight(box_size(rect)));
            }
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let frame = rd.widget::<TileFrame<A>>();
        let header = frame.tiles.sizing(frame.kind).map_or(0.0, |s| s.header());
        let size = cx.size();
        let boxes = Boxes::new(
            size.width,
            size.height,
            inset(rd, frame.look),
            header,
            cx.scale(),
        );
        self.clip = boxes.clip;
        let mut next = cx.first_child();
        let mut place = |cx: &mut PlaceCx<'_>, [x, y, _, _]: [f32; 4]| {
            if let Some(child) = next {
                next = cx.next_sibling(child);
                cx.place(child, x, y);
            }
        };
        if self.named.grip {
            place(cx, boxes.header);
        }
        if self.named.content {
            place(cx, boxes.content);
        }
        for (i, rect) in [boxes.e, boxes.s, boxes.se].into_iter().enumerate() {
            if self.named.handles[i] {
                place(cx, rect);
            }
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let frame = rd.widget::<TileFrame<A>>();
        let look = frame.look;
        let size = cx.size();
        let recipe = look.recipe(rd, Part::Raised, Finish::Neutral);
        if let Some(lift) = cx.row(usize::from(LIFT)) {
            cx.group(lift, |cx| {
                let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
                let _ink = paint_part(cx, look, part);
            });
        }
        // A resize runs Measure, Place and Paint, not Props: ask for the
        // clip row's new box.
        if self
            .written
            .is_some_and(|written| written.clip != clip_params(self.clip))
        {
            cx.request_props();
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let full = cx.full();
        let (Some(lift), Some(clip)) = (cx.row(usize::from(LIFT)), cx.row(usize::from(CLIP)))
        else {
            return;
        };
        let origin = cx
            .origin_row()
            .and_then(|row| RowIndex::new(row.index()).ok());
        let now = Written {
            origin,
            clip: clip_params(self.clip),
        };
        let last = if full { None } else { self.written };
        if last.map(|last| last.origin) != Some(now.origin) {
            cx.delta()
                .write_row(lift, RowLocal::new(origin, RowKind::Affine));
        }
        if last.map(|last| last.clip) != Some(now.clip) {
            let mut row = RowLocal::new(RowIndex::new(lift.index()).ok(), RowKind::Clip);
            row.params = now.clip;
            if now.clip == [0.0; 4] {
                // No area: nothing under it shows.
                row.opacity = 0.0;
            }
            cx.delta().write_row(clip, row);
        }
        self.written = Some(now);
    }
}

/// An axis's size: its maximum when finite, its minimum otherwise.
const fn fill(min: f32, max: f32) -> f32 {
    if max.is_finite() { max } else { min }
}

/// A box's size.
const fn box_size([_, _, w, h]: [f32; 4]) -> Size {
    Size::new(w, h)
}

/// The clip row's box: the clip box, or zero when it has no area.
fn clip_params([x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
    if x0 < x1 && y0 < y1 {
        [x0, y0, x1, y1]
    } else {
        [0.0; 4]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame's body, per tile: it keeps what decides its rows, not the
    /// rows (two of them would be 136 bytes).
    #[test]
    fn a_frame_body_stays_small() {
        assert_eq!(size_of::<TileFrameBody<()>>(), 52);
    }
}
