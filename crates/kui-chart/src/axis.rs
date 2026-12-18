//! The chart's two axes, one node each.
//!
//! - **The value axis** ([`AxisY`]) writes each tick of the tick set its
//!   height asks for, as the locale writes the chart's unit, right-aligned
//!   beside the plot. Its width is the widest label plus a gap, rounded up
//!   to [`Y_QUANTUM`](crate::chart::Y_QUANTUM): a pure function of the
//!   data and the size, so a chart whose data fell from 1,000,000 to 900
//!   is as wide as a fresh one over the same data. It reads only the tick
//!   memo and the locale: a write inside the same ticks runs it not at
//!   all. Its figures are drawn as parts ([`crate::labels::Split`]), so
//!   it shapes nothing as its ticks change.
//! - **The category axis** ([`AxisX`]) writes the categories' labels
//!   under the plot, each centred under its category and whole: where
//!   they do not fit side by side it shows every k-th, the smallest k
//!   whose labels clear one another, and never more than
//!   [`MAX_X_LABELS`]. A day shows its year on the first label shown and
//!   where the year changes. It reads the label memo and the locale, and
//!   the data itself only past [`CAT_INLINE`](crate::chart::CAT_INLINE)
//!   categories.

use std::cell::RefCell;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::layout::{Align, Align2, Size};
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Lens, MeasureCx, PaintCx, Rd, State, StateId, lane};
use kui_locale::{DateForm, DateText, Locale};
use kui_text::StyleId;
use kui_widgets::{Widget, WidgetProps};

use crate::chart::{ChartState, Stack, X_GAP, Y_GAP, Y_QUANTUM, pad};
use crate::labels::{self, Laid, Split, Unit};
use crate::plot::tick_y;
use crate::roles::{Role, paint};
use crate::ticks::MAX_TARGET;
use crate::{CatLabel, Cats, kinds};

/// The most ticks a value axis shows.
const MAX_Y_LABELS: usize = MAX_TARGET as usize + 1;

/// The bytes a value label may draw, for the axis's glyph reserve.
const Y_LABEL_BYTES: u32 = 40;

/// The value axis's node.
#[derive(PartialEq)]
pub(crate) struct AxisY {
    pub(crate) st: StateId<ChartState>,
    pub(crate) stack: Stack,
    pub(crate) unit: Unit,
    pub(crate) figures: StyleId,
}

impl Widget for AxisY {
    type Body = AxisYBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE.glyph_run(MAX_Y_LABELS as u32 * Y_LABEL_BYTES),
            ..MountSpec::new(kinds::AXIS_Y).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> AxisYBody {
        AxisYBody {
            laid: RefCell::new(YLabels::EMPTY),
        }
    }
}

/// The value labels as the axis's Measure laid them out, for its Paint.
#[derive(Clone, Copy)]
struct YLabels {
    labels: [(Split, Laid); MAX_Y_LABELS],
    count: u8,
    pad: f32,
}

impl YLabels {
    const EMPTY: Self = Self {
        labels: [(Split::EMPTY, Laid::ZERO); MAX_Y_LABELS],
        count: 0,
        pad: 0.0,
    };
}

/// The value axis's body.
pub(crate) struct AxisYBody {
    laid: RefCell<YLabels>,
}

impl Body for AxisYBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let axis = rd.widget::<AxisY>();
        let c = cx.constraints();
        let pad = pad(cx, axis.figures);
        let plot_h = (c.max.height - 2.0 * pad).max(0.0);
        let ticks = *rd
            .memo(rd.state(axis.st).tick_sets(axis.stack))
            .for_length(plot_h);
        let loc = rd.locale();
        let mut laid = self.laid.borrow_mut();
        let mut widest = 0.0_f32;
        let count = ticks.count.min(MAX_Y_LABELS as u8);
        for (i, slot) in (0..count).zip(laid.labels.iter_mut()) {
            let split = Split::of(&labels::value(ticks.tick(i), &ticks, axis.unit, loc));
            let size = labels::measure(cx, &split, axis.figures);
            widest = widest.max(size.width);
            *slot = (split, size);
        }
        laid.count = count;
        laid.pad = pad;
        let width = ((widest + Y_GAP) / Y_QUANTUM).ceil() * Y_QUANTUM;
        c.constrain(Size::new(width, c.max.height))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let axis = rd.widget::<AxisY>();
        // Measure's reads, so a change of either repaints what it laid out.
        let _ = rd.memo(rd.state(axis.st).tick_sets(axis.stack));
        let _ = rd.locale();
        let size = cx.size();
        let laid = self.laid.get_mut();
        let ink = paint(axis.look, Role::AxisText);
        let plot_h = (size.height - 2.0 * laid.pad).max(0.0);
        let right = size.width - Y_GAP;
        for (i, (split, size)) in (0..laid.count).zip(&laid.labels) {
            let y = laid.pad + tick_y(i, laid.count, plot_h);
            labels::draw(cx, split, size, [right, y], axis.figures, ink);
        }
    }
}

/// The most category labels an axis shows.
pub const MAX_X_LABELS: usize = 24;

/// The least space between two category labels, in points.
pub const X_LABEL_GAP: f32 = 8.0;

/// The bytes a category label may draw, for the axis's glyph reserve.
const X_LABEL_BYTES: u32 = 32;

/// The category axis's node.
pub(crate) struct AxisX<S> {
    pub(crate) data: Lens<S, Local<Cats>>,
    pub(crate) st: StateId<ChartState>,
    pub(crate) text: StyleId,
}

impl<S> PartialEq for AxisX<S> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data && self.st == other.st && self.text == other.text
    }
}

impl<S: State> Widget for AxisX<S> {
    type Body = AxisXBody<S>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            // One more than the most shown: the stride's last label.
            reserve: RecordReserve::NONE.glyph_run((MAX_X_LABELS as u32 + 1) * X_LABEL_BYTES),
            ..MountSpec::new(kinds::AXIS_X).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> AxisXBody<S> {
        AxisXBody {
            shown: RefCell::new(XLabels::EMPTY),
            _data: PhantomData,
        }
    }
}

/// A shown category label: its category, its text and its width.
#[derive(Clone, Copy)]
struct XLabel {
    cat: u32,
    text: DateText,
    width: f32,
}

/// The labels the axis's Measure chose, for its Paint.
#[derive(Clone, Copy)]
struct XLabels {
    labels: [XLabel; MAX_X_LABELS + 1],
    count: u8,
    /// The categories' pitch.
    pitch: f32,
}

impl XLabels {
    const EMPTY: Self = Self {
        labels: [XLabel {
            cat: 0,
            text: DateText::EMPTY,
            width: 0.0,
        }; MAX_X_LABELS + 1],
        count: 0,
        pitch: 0.0,
    };
}

/// The category axis's body.
pub(crate) struct AxisXBody<S> {
    shown: RefCell<XLabels>,
    _data: PhantomData<fn(&S)>,
}

/// The category labels: the memo's, or the data's past
/// [`CAT_INLINE`](crate::chart::CAT_INLINE).
fn cat_labels<'f, S: State, L: lane::Lane>(rd: &Rd<'f, L>, axis: &AxisX<S>) -> &'f [CatLabel] {
    let held = rd.memo(rd.state(axis.st).cat_axis());
    if held.overflows() {
        rd.local(rd.field(axis.data)).cats()
    } else {
        held.labels()
    }
}

/// `label` as the axis writes it: a day with its year when `year`.
fn cat_text(label: &CatLabel, year: bool, loc: &Locale) -> DateText {
    match label {
        CatLabel::Day(day) if year => labels::date(*day, DateForm::Medium, loc),
        _ => labels::cat(label, loc),
    }
}

/// The year of a day's label; `None` for any other label.
const fn year_of(label: &CatLabel) -> Option<i32> {
    match label {
        CatLabel::Day(day) => Some(day.year()),
        _ => None,
    }
}

/// The stride at which `count` labels `widest` wide clear one another at
/// `pitch` apart: a multiple of `least`.
fn stride(widest: f32, pitch: f32, least: usize) -> usize {
    if pitch <= 0.0 {
        return usize::MAX;
    }
    let need = ((widest + X_LABEL_GAP) / pitch).ceil().max(1.0) as usize;
    need.div_ceil(least).max(1) * least
}

impl<S: State> Body for AxisXBody<S> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let axis = rd.widget::<AxisX<S>>();
        let c = cx.constraints();
        let labels = cat_labels(rd, &axis.widget);
        let loc = rd.locale();
        let mut shown = self.shown.borrow_mut();
        shown.count = 0;
        let n = labels.len();
        let width = c.max.width;
        if n == 0 || width.is_nan() || width <= 0.0 {
            return c.constrain(c.max);
        }
        let pitch = width / n as f32;
        shown.pitch = pitch;
        // Only every `least`-th label can show; measure those.
        let least = n.div_ceil(MAX_X_LABELS);
        let years = year_of(&labels[0]) != year_of(&labels[(n - 1) / least * least]);
        let mut widest = 0.0_f32;
        for (i, label) in labels.iter().enumerate().step_by(least) {
            let text = cat_text(label, i == 0 || years, loc);
            widest = widest.max(cx.text(text.as_str(), axis.text).size.width);
        }
        let k = stride(widest, pitch, least);
        let mut year = None;
        for (i, label) in labels.iter().enumerate().step_by(k) {
            let at = usize::from(shown.count);
            if at == shown.labels.len() {
                break;
            }
            let this = year_of(label);
            let text = cat_text(label, i == 0 || this != year, loc);
            year = this;
            let width = cx.text(text.as_str(), axis.text).size.width;
            shown.labels[at] = XLabel {
                cat: i as u32,
                text,
                width,
            };
            shown.count += 1;
        }
        c.constrain(c.max)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let axis = rd.widget::<AxisX<S>>();
        // Measure's reads, so a change of either repaints what it laid out.
        let _ = cat_labels(rd, &axis.widget);
        let _ = rd.locale();
        let size = cx.size();
        let shown = self.shown.get_mut();
        let ink = paint(axis.look, Role::AxisText);
        let top = Align2::new(Align::Min, Align::Min);
        for label in &shown.labels[..usize::from(shown.count)] {
            let centre = (label.cat as f32 + 0.5) * shown.pitch;
            let max = (size.width - label.width).max(0.0);
            let x = (centre - label.width / 2.0).clamp(0.0, max);
            cx.text_str_unbounded([x, X_GAP], label.text.as_str(), axis.text, top, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::stride;

    #[test]
    fn the_stride_is_the_least_that_clears() {
        // 40-point labels need 48 points: 1 at a 50-point pitch, 2 at 30.
        assert_eq!(stride(40.0, 50.0, 1), 1);
        assert_eq!(stride(40.0, 30.0, 1), 2);
        assert_eq!(stride(40.0, 10.0, 1), 5);
        // A multiple of the least.
        assert_eq!(stride(40.0, 10.0, 2), 6);
        assert_eq!(stride(1.0, 100.0, 3), 3);
        assert_eq!(stride(1.0, 0.0, 1), usize::MAX);
    }
}
