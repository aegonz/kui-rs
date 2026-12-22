//! [`Progress`]: a bar filled as far as a value goes.

use std::marker::PhantomData;

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_records::KindId;

use crate::change::ReadSource;
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::WidgetProps;
use crate::widget::Widget;

/// The bar's height, in points: a [`BusyBar`](crate::BusyBar)'s, so one can
/// take the other's place and nothing moves.
const HEIGHT: f32 = 4.0;

/// The track's records and the fill's, reserved at mount so Paint never
/// grows a buffer.
const RESERVE: RecordReserve = RecordReserve::NONE
    .records(KindId::Quad, Part::TRACK.cap())
    .records(KindId::Quad, Part::FILL.cap());

/// A bar as wide as its place, filled from the left as far as its value
/// goes: progress, or a meter of something that has a limit.
///
/// The value is a share of [`Self::limit`], 1.0 unless set, from any `f32`
/// source: a constant, a cell (a worker's `Latest` too) or a memo. It is
/// read in Paint, so a new value costs one Paint, and one too small to move
/// the fill's end by a device pixel redraws nothing on the screen. The fill
/// jumps to the value: a glide would show an amount that is not true yet.
///
/// A meter turns with [`Self::tones`]: `Warning` from one value on and
/// `Negative` above another. A value past the limit fills the bar; one
/// below zero, and one that is no number, leave it empty. Say the amount in
/// words beside it: the bar has no text, and colour alone tells not
/// everyone.
///
/// Under an unbounded width (in a row) it is as narrow as it may be, which
/// is nothing: give it a width.
///
/// ```
/// use kui_core::cells::{Latest, Local};
/// use kui_core::phase::StateId;
/// use kui_widgets::{Progress, Ui};
///
/// kui_core::state! {
///     struct Budget {
///         imported: Latest<f32>,
///         spent: Local<f32>,
///     }
/// }
///
/// fn view(ui: &mut Ui<'_>, budget: StateId<Budget>) {
///     ui.add(Progress::of(Budget::imported(budget)));
///     // A meter: 500 is all there is, and 400 is close.
///     ui.add(
///         Progress::of(Budget::spent(budget))
///             .limit(500.0)
///             .tones(400.0, 500.0),
///     );
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Progress<V = f32> {
    value: V,
    limit: f32,
    tones: Option<(f32, f32)>,
}

impl Progress {
    /// A bar filled as far as `value` goes, from 0.0 to 1.0.
    #[must_use]
    pub const fn of<V: ReadSource<f32>>(value: V) -> Progress<V> {
        Progress {
            value,
            limit: 1.0,
            tones: None,
        }
    }
}

impl<V: ReadSource<f32>> Progress<V> {
    /// The value that fills the bar. One that is not above zero, or no
    /// number, leaves the bar empty.
    #[must_use]
    pub const fn limit(mut self, limit: f32) -> Self {
        self.limit = limit;
        self
    }

    /// `Warning` from `warning` on, `Negative` above `negative`, in the
    /// value's own unit.
    #[must_use]
    pub const fn tones(mut self, warning: f32, negative: f32) -> Self {
        self.tones = Some((warning, negative));
        self
    }

    /// What the bar says of itself: the one place its value is read.
    fn facts(&self, rd: &Rd<'_, lane::Paint>) -> Facts {
        Facts::of(self.value.read_value(rd), self.limit, self.tones)
    }
}

/// What a bar shows: how full, and in which finish.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Facts {
    /// The filled share, from 0.0 to 1.0.
    share: f32,
    finish: Finish,
}

impl Facts {
    fn of(value: f32, limit: f32, tones: Option<(f32, f32)>) -> Self {
        let share = value / limit;
        // NaN fails both tests, and so does any share of no limit.
        let share = if limit > 0.0 && share > 0.0 {
            share.min(1.0)
        } else {
            0.0
        };
        let finish = match tones {
            Some((_, negative)) if value > negative => Finish::Negative,
            Some((warning, _)) if value >= warning => Finish::Warning,
            _ => Finish::Primary,
        };
        Self { share, finish }
    }
}

impl<V: ReadSource<f32>> Widget for Progress<V> {
    type Body = ProgressBody<V>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RESERVE,
            // Only a node with a segment paints.
            ..MountSpec::new(kinds::PROGRESS).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> ProgressBody<V> {
        ProgressBody(PhantomData)
    }
}

/// [`Progress`]'s body. It keeps nothing.
pub struct ProgressBody<V>(PhantomData<fn() -> V>);

impl<V: ReadSource<f32>> Body for ProgressBody<V> {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (scale, c) = (cx.scale(), cx.constraints());
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            c.min.width
        };
        c.constrain(Size::new(width, (HEIGHT * scale).round() / scale))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let bar = rd.widget::<Progress<V>>();
        let look = bar.look;
        look.assert_themed();
        let facts = bar.facts(rd);
        let (Size { width, height }, scale) = (cx.size(), cx.scale());
        if width * scale < 1.0 || height * scale < 1.0 {
            return;
        }
        let track = look.recipe(rd, Part::TRACK, Finish::Neutral);
        let groove = PartDraw::new(track, State::Idle, [0.0, 0.0, width, height]);
        let _ = paint_part(cx, look, groove);
        // In whole device pixels, so a value too close to the last one to
        // show records the same quad, and the screen is not redrawn.
        let end = (width * facts.share * scale).round() / scale;
        if end > 0.0 {
            let fill = look.recipe(rd, Part::FILL, facts.finish);
            // Shorter than the bar is high, it is a dot that grows inside
            // the groove's round end; a full-height sliver would stick out.
            let half = 0.5 * height.min(end);
            let (top, bottom) = (0.5 * height - half, 0.5 * height + half);
            let filled = PartDraw::new(fill, State::Idle, [0.0, top, end, bottom]);
            let _ = paint_part(cx, look, filled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How full, and in which finish, for each kind of value.
    #[test]
    fn a_value_fills_its_share_and_no_number_fills_nothing() {
        let share = |value, limit| Facts::of(value, limit, None).share;
        assert_eq!(share(0.25, 1.0), 0.25);
        assert_eq!(share(250.0, 500.0), 0.5);
        assert_eq!(share(600.0, 500.0), 1.0, "past the limit: full");
        for (value, limit) in [
            (0.0, 1.0),
            (-1.0, 1.0),
            (f32::NAN, 1.0),
            (1.0, 0.0),
            (1.0, -2.0),
            (-1.0, -2.0),
            (1.0, f32::NAN),
        ] {
            assert_eq!(share(value, limit), 0.0, "{value} of {limit}");
        }
        assert_eq!(share(f32::INFINITY, 1.0), 1.0);
    }

    /// The tones turn at their own values: `Warning` at the first,
    /// `Negative` only above the second.
    #[test]
    fn a_meter_turns_at_its_tones() {
        let finish = |value| Facts::of(value, 500.0, Some((400.0, 500.0))).finish;
        assert_eq!(finish(399.0), Finish::Primary);
        assert_eq!(finish(400.0), Finish::Warning);
        assert_eq!(finish(500.0), Finish::Warning, "at the limit, not over");
        assert_eq!(finish(500.5), Finish::Negative);
        assert_eq!(finish(f32::NAN), Finish::Primary);
        assert_eq!(Facts::of(9.0, 1.0, None).finish, Finish::Primary);
    }
}
