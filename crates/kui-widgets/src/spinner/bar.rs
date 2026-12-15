//! [`BusyBar`]: a progress bar with no known end.

use std::marker::PhantomData;
use std::time::Duration;

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, PropsCx, Rd, lane};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::WidgetProps;
use crate::segmented::BoolSource;
use crate::widget::Widget;

use super::wait::{Cycle, SHOW_AFTER, Wait};

/// The bar's height, in points: a progress bar's.
const HEIGHT: f32 = 4.0;
/// The moving part's share of the bar.
const SHARE: f32 = 0.3;
/// There and back.
const SWEEP: Duration = Duration::from_millis(1600);

/// The row the whole bar is drawn with: its strength.
const BAR: usize = 0;
/// The moving part's row, under [`BAR`]: its place.
const MOVING: usize = 1;

/// The track's records and the fill's, reserved at mount so Paint never
/// grows a buffer.
const RESERVE: RecordReserve = RecordReserve::NONE
    .records(KindId::Quad, Part::TRACK.cap())
    .records(KindId::Quad, Part::FILL.cap());

/// A bar as wide as its place with a part of it going back and forth: work
/// of unknown length, where a progress bar will stand once it is known.
///
/// The delay, the fade-in, what it costs, what stops it and what it draws
/// over are [`Spinner`](crate::Spinner)'s. Where motion is reduced nothing
/// travels: the whole bar is filled and fades slowly down and back.
///
/// It draws the theme's [`Part::TRACK`] and [`Part::FILL`]. Under an
/// unbounded width it is as narrow as it may be: give it a width.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::StateId;
/// use kui_widgets::{BusyBar, Ui};
///
/// kui_core::state! {
///     struct Export {
///         running: Local<bool>,
///     }
/// }
///
/// fn view(ui: &mut Ui<'_>, export: StateId<Export>) {
///     ui.add(BusyBar::new().active(Export::running(export)));
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusyBar<A = bool> {
    active: A,
    after: Duration,
}

impl Default for BusyBar {
    fn default() -> Self {
        Self::new()
    }
}

impl BusyBar {
    /// 4 points tall, shown once the wait has lasted 300 ms.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: true,
            after: SHOW_AFTER,
        }
    }
}

impl<A: BoolSource> BusyBar<A> {
    /// On while `active` says so, as [`Spinner::active`](crate::Spinner::active).
    #[must_use]
    pub fn active<B: BoolSource>(self, active: B) -> BusyBar<B> {
        BusyBar {
            active,
            after: self.after,
        }
    }

    /// Shown once the wait has lasted `delay`, as
    /// [`Spinner::after`](crate::Spinner::after).
    #[must_use]
    pub const fn after(mut self, delay: Duration) -> Self {
        self.after = delay;
        self
    }
}

impl<A: BoolSource> Widget for BusyBar<A> {
    type Body = BusyBarBody<A>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::WAKES,
            reserve: RESERVE,
            rows: 2,
            ..MountSpec::new(kinds::BUSY_BAR).segment(SegmentSpec {
                overlay: true,
                root: true,
            })
        }
    }

    fn make() -> Self::Body {
        BusyBarBody {
            wait: Wait::default(),
            strength: 1.0,
            shift: 0.0,
            widget: PhantomData,
        }
    }
}

/// [`BusyBar`]'s body: its wait, and what its last Paint gave its rows.
pub struct BusyBarBody<A> {
    wait: Wait,
    strength: f32,
    shift: f32,
    widget: PhantomData<fn() -> A>,
}

impl<A: BoolSource> Body for BusyBarBody<A> {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (scale, c) = (cx.scale(), cx.constraints());
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            c.min.width
        };
        c.constrain(Size::new(width, (HEIGHT * scale).round() / scale))
    }

    /// The records stay the same from step to step: the parts are drawn
    /// with the node's rows, which Props moves and fades.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let props = rd.widget::<BusyBar<A>>();
        let look = props.look;
        look.assert_themed();
        let cycle = Cycle {
            period: SWEEP,
            step: None,
        };
        let active = props.active.read_bool(rd);
        let Some(shown) = self.wait.show(cx, look, active, props.after, cycle) else {
            return;
        };
        let (Some(bar), Some(moving)) = (cx.row(BAR), cx.row(MOVING)) else {
            return;
        };
        let Size { width, height } = cx.size();
        let (long, shift) = match shown.at {
            Some(at) => {
                // Whole device pixels: its two ends snap alike, so its
                // length stays the same as it moves. Rounded, not raised: a
                // share of a whole width is a hair over a whole pixel in
                // `f32` (0.3 of 200 is 60.000004).
                let scale = cx.scale();
                let long = (width * SHARE * scale).round() / scale;
                let long = long.max(height).min(width);
                // Slow at the ends, as a thing that turns round is.
                let gone = at.as_secs_f32() / SWEEP.as_secs_f32();
                let along = 0.5 - 0.5 * (gone * std::f32::consts::TAU).cos();
                (long, along * (width - long))
            }
            None => (width, 0.0),
        };
        if !cx.is_recheck() {
            (self.strength, self.shift) = (shown.strength, shift);
        }
        cx.request_props();
        let track = look.recipe(rd, Part::TRACK, Finish::Neutral);
        let fill = look.recipe(rd, Part::FILL, Finish::Primary);
        cx.group(bar, |cx| {
            let rect = [0.0, 0.0, width, height];
            let _ink = paint_part(cx, look, PartDraw::new(track, State::Idle, rect));
        });
        cx.group(moving, |cx| {
            let rect = [0.0, 0.0, long, height];
            let _ink = paint_part(cx, look, PartDraw::new(fill, State::Idle, rect));
        });
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let (Some(bar), Some(moving)) = (cx.row(BAR), cx.row(MOVING)) else {
            return;
        };
        let under = |row: kui_records::PropId| RowIndex::new(row.index()).ok();
        let mut strength = RowLocal::new(cx.origin_row().and_then(under), RowKind::Opacity);
        strength.opacity = self.strength;
        cx.delta().write_row(bar, strength);
        let place = RowLocal::new(under(bar), RowKind::Affine).with_translation(self.shift, 0.0);
        cx.delta().write_row(moving, place);
    }
}
