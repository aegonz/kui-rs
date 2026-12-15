//! [`Skeleton`]: still blocks where text will be, while it loads.

use std::time::Duration;

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_core::time::FrameInstant;

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::WidgetProps;
use crate::spinner::SHOW_AFTER;
use crate::widget::Widget;

/// The most rows one skeleton draws: its records are reserved for them at
/// mount, so a change of the count never mounts it again.
pub const MAX_SKELETON_ROWS: u8 = 16;

/// A row's height, in points: about a line of running text's ink.
const ROW: f32 = 12.0;
/// The space between two rows, in points: a line's pitch is 20.
const GAP: f32 = 8.0;
/// Its width where the space it is given has no bound, in points.
const WIDTH: f32 = 240.0;
/// The rows' widths, as parts of the whole, by turns: ragged, as text is.
const WIDTHS: [f32; 5] = [1.0, 0.94, 0.86, 0.97, 0.9];
/// The last row's width, of two or more: a paragraph's short last line.
const LAST: f32 = 0.6;

/// Rows of still blocks in the place of text that is loading.
///
/// **It does not flash.** For its first 300 ms it draws nothing, as a
/// [`Spinner`](crate::Spinner) does, so an answer sooner than that shows
/// with no placeholder at all; [`Self::after`] changes the delay. Then it
/// draws its blocks once and **asks for no frame again**: it does not
/// shimmer, since a sweep over a whole screen would draw it again at every
/// refresh to say nothing. Mount it while the content loads, in the
/// content's place.
///
/// It takes the width it is given (240 points where that has no bound),
/// and its rows' height: each row 12 points, 8 between them.
///
/// ```
/// use kui_widgets::{Skeleton, Ui};
///
/// fn view(ui: &mut Ui<'_>, loading: bool) {
///     if loading {
///         ui.add(Skeleton::rows(6));
///     }
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skeleton {
    rows: u8,
    after: Duration,
}

impl Skeleton {
    /// `rows` rows, from 1 to [`MAX_SKELETON_ROWS`].
    #[must_use]
    pub const fn rows(rows: u8) -> Self {
        let rows = if rows == 0 {
            1
        } else if rows > MAX_SKELETON_ROWS {
            MAX_SKELETON_ROWS
        } else {
            rows
        };
        Self {
            rows,
            after: SHOW_AFTER,
        }
    }

    /// Shown once it has been mounted for `delay`. [`Duration::ZERO`] shows
    /// it at once.
    #[must_use]
    pub const fn after(mut self, delay: Duration) -> Self {
        self.after = delay;
        self
    }
}

impl Widget for Skeleton {
    type Body = SkeletonBody;

    fn spec(&self) -> MountSpec {
        let chassis = Part::SKELETON.chassis();
        MountSpec {
            flags: NodeFlags::WAKES,
            reserve: chassis.with_extra_quads(chassis.quads * u32::from(MAX_SKELETON_ROWS - 1)),
            rows: chassis.rows,
            ..MountSpec::new(kinds::SKELETON).segment(chassis.segment)
        }
    }

    fn make() -> SkeletonBody {
        SkeletonBody { since: None }
    }
}

/// [`Skeleton`]'s body: when it was first painted.
pub struct SkeletonBody {
    since: Option<FrameInstant>,
}

impl Body for SkeletonBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let rows = f32::from(rd.widget::<Skeleton>().rows);
        let max = cx.constraints().max.width;
        let width = if max.is_finite() { max } else { WIDTH };
        let height = rows * ROW + (rows - 1.0) * GAP;
        cx.constraints().constrain(Size::new(width, height))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let props = rd.widget::<Skeleton>();
        let now = cx.sample_time();
        let since = self.since.unwrap_or(now);
        if !cx.is_recheck() {
            self.since = Some(since);
        }
        if now - since < props.after {
            cx.repaint_at(since + props.after);
            return;
        }
        let look = props.look;
        let recipe = look.recipe(rd, Part::SKELETON, Finish::Neutral);
        let (size, scale) = (cx.size(), cx.scale());
        let px = |points: f32| (points * scale).round() / scale;
        let rows = props.rows;
        for row in 0..rows {
            let share = if rows > 1 && row == rows - 1 {
                LAST
            } else {
                WIDTHS[usize::from(row) % WIDTHS.len()]
            };
            let top = px(f32::from(row) * (ROW + GAP));
            let bottom = px(f32::from(row) * (ROW + GAP) + ROW).min(size.height);
            let right = px(size.width * share);
            if bottom <= top || right <= 0.0 {
                continue;
            }
            let _ink = paint_part(
                cx,
                look,
                PartDraw::new(recipe, State::Idle, [0.0, top, right, bottom]),
            );
        }
    }
}
