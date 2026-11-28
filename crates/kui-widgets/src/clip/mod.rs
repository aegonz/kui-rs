//! [`Clip`]: a container that cuts what it holds at its own box.

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, lane};
use kui_records::{RowIndex, RowKind, RowLocal};

use crate::kinds;

/// A container that clips its children to its box, named with
/// [`crate::Ui::clip`].
///
/// It lays its children out where it sits, as a component does: each is
/// measured under the constraints the clip was given, not loosened, and
/// placed at its origin, so wrapping content in a clip changes only what
/// shows. Anything they draw past its box is cut, by one `RowKind::Clip`
/// row they hang from: no record of theirs is clipped one by one, and a
/// label inside pays nothing for it.
///
/// What a clip cuts did not fit: the overflow counter (kui-core's
/// `counters` feature) still counts a child placed past its edge.
///
/// The clip is axis-aligned. For a panel with a rim and rounded corners,
/// clip inside them with [`crate::Surface::clipped`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clip;

impl Clip {
    /// A segment root that records nothing, with the clip row its
    /// descendants hang from.
    pub(crate) const fn spec() -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE,
            rows: 1,
            ..MountSpec::new(kinds::CLIP)
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        }
    }
}

/// [`Clip`]'s body: it keeps its box and what its clip row was last
/// written with.
pub struct ClipBody {
    /// The box Place last laid out, `[x0, y0, x1, y1]`.
    clip: [f32; 4],
    /// What Props last wrote (`None` before the first Props).
    written: Option<ClipRow>,
}

impl ClipBody {
    pub(crate) const fn new() -> Self {
        Self {
            clip: [0.0; 4],
            written: None,
        }
    }
}

/// What decides a clip row: its parent and its box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ClipRow {
    pub(crate) parent: Option<RowIndex>,
    pub(crate) params: [f32; 4],
}

impl ClipRow {
    /// The row: the box, or no area and opacity 0 when the box has none
    /// (a box with no area clips nothing in the renderer, so what hangs
    /// from it is hidden instead).
    pub(crate) fn row(self) -> RowLocal {
        let mut row = RowLocal::new(self.parent, RowKind::Clip);
        if self.params == [0.0; 4] {
            row.opacity = 0.0;
        } else {
            row.params = self.params;
        }
        row
    }
}

/// The clip row's box: `[x0, y0, x1, y1]`, or zero when it has no area.
pub(crate) fn clip_params([x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
    if x0 < x1 && y0 < y1 {
        [x0, y0, x1, y1]
    } else {
        [0.0; 4]
    }
}

/// Write the clip row `row` of a node whose box is `clip`, when its parent
/// or its box changed since `written` (or on a full pass); returns what
/// was written.
pub(crate) fn write_clip(
    cx: &mut PropsCx<'_>,
    row: usize,
    clip: [f32; 4],
    written: Option<ClipRow>,
) -> Option<ClipRow> {
    let id = cx.row(row)?;
    let now = ClipRow {
        parent: cx
            .origin_row()
            .and_then(|origin| RowIndex::new(origin.index()).ok()),
        params: clip_params(clip),
    };
    if cx.full() || written != Some(now) {
        cx.delta().write_row(id, now.row());
    }
    Some(now)
}

impl Body for ClipBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let mut size = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let measured = cx.measure(child, c);
            size = Size::new(
                size.width.max(measured.width),
                size.height.max(measured.height),
            );
        }
        c.constrain(size)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let size = cx.size();
        self.clip = [0.0, 0.0, size.width, size.height];
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, 0.0, 0.0);
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        // A resize runs Place and Paint, not Props: ask for the row's new
        // box.
        if self
            .written
            .is_some_and(|written| written.params != clip_params(self.clip))
        {
            cx.request_props();
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.written = write_clip(cx, 0, self.clip, self.written);
    }
}
