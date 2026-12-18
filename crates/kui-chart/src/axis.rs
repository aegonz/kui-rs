//! The chart's two axes, one node each. On a horizontal chart they trade
//! places: the categories down the left, the values under the plot.
//!
//! - **The value axis** ([`AxisY`]) writes each tick of the tick set its
//!   length asks for, as the locale writes the chart's unit, right-aligned
//!   beside the plot (centred under each tick when horizontal). Its width is the widest label plus a gap, rounded up
//!   to [`Y_QUANTUM`](crate::chart::Y_QUANTUM): a pure function of the
//!   data and the size, so a chart whose data fell from 1,000,000 to 900
//!   is as wide as a fresh one over the same data. It reads only the tick
//!   memo and the locale: a write inside the same ticks runs it not at
//!   all. Its figures are drawn as parts ([`crate::labels::Split`]), so
//!   it shapes nothing as its ticks change. Under a horizontal chart its
//!   height is one line, and its labels stand at most one a
//!   [`ACROSS_INTERVAL`](crate::chart::ACROSS_INTERVAL).
//! - **The category axis** ([`AxisX`]) writes the categories' labels
//!   under the plot, each centred under its category, kept inside the
//!   axis, and whole: where they do not fit side by side it shows every
//!   k-th, the smallest k whose labels clear one another by
//!   [`X_LABEL_GAP`] where they are drawn (the end labels' shift inside
//!   the axis counted), and never more than [`MAX_X_LABELS`]. A day shows
//!   its year on the first label shown and where the year changes. It
//!   reads the label memo and the locale: never the data, so a write that
//!   keeps the labels runs it not at all. Down a horizontal chart's left
//!   it writes each label right-aligned beside its bars, at a stride whose
//!   lines clear one another, and is as wide as its widest label (a third
//!   of the chart at most: a wider name runs under the plot's edge,
//!   whole).

use std::cell::RefCell;

use kui_core::layout::{Align, Align2, Size};
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, StateId, lane};
use kui_locale::{DateForm, DateText, Locale};
use kui_text::StyleId;
use kui_widgets::{Widget, WidgetProps};

use crate::chart::{ChartState, Stack, X_GAP, Y_GAP, Y_QUANTUM, pad};
use crate::labels::{self, Laid, Split, Unit};
use crate::plot::tick_at;
use crate::roles::{Role, paint};
use crate::ticks::MAX_TARGET;
use crate::{CatLabel, kinds};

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
    /// Under a horizontal chart's plot, else beside a vertical one's.
    pub(crate) horizontal: bool,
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
        let (pad, length) = if axis.horizontal {
            (0.0, c.max.width)
        } else {
            let pad = pad(cx, axis.figures);
            (pad, (c.max.height - 2.0 * pad).max(0.0))
        };
        let ticks = *rd
            .memo(rd.state(axis.st).tick_sets(axis.stack))
            .for_axis(length, axis.horizontal);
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
        if axis.horizontal {
            return c.constrain(c.max);
        }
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
        if axis.horizontal {
            // Each label centred under its tick, kept inside the axis; one
            // that would come within the label gap of the last one drawn
            // (long labels, a short axis) is left out.
            let mut end = f32::NEG_INFINITY;
            for (i, (split, laid_out)) in (0..laid.count).zip(&laid.labels) {
                let x = tick_at(i, laid.count, size.width, true);
                let w = laid_out.width;
                let right = (x + w / 2.0).clamp(w.min(size.width), size.width);
                if right - w < end + X_LABEL_GAP {
                    continue;
                }
                end = right;
                let y = X_GAP + laid_out.height / 2.0;
                labels::draw(cx, split, laid_out, [right, y], axis.figures, ink);
            }
            return;
        }
        let plot_h = (size.height - 2.0 * laid.pad).max(0.0);
        let right = size.width - Y_GAP;
        for (i, (split, size)) in (0..laid.count).zip(&laid.labels) {
            let y = laid.pad + tick_at(i, laid.count, plot_h, false);
            labels::draw(cx, split, size, [right, y], axis.figures, ink);
        }
    }
}

/// The most category labels an axis shows.
pub const MAX_X_LABELS: usize = 24;

/// The least space between two category labels under a vertical chart, in
/// points.
pub const X_LABEL_GAP: f32 = 8.0;

/// The least space between two category labels down a horizontal chart's
/// left, in points.
const LINE_GAP: f32 = 2.0;

/// The bytes a category label may draw, for the axis's glyph reserve.
const X_LABEL_BYTES: u32 = 32;

/// The category axis's node.
#[derive(PartialEq)]
pub(crate) struct AxisX {
    pub(crate) st: StateId<ChartState>,
    pub(crate) text: StyleId,
    /// Down a horizontal chart's left, else under a vertical one's plot.
    pub(crate) horizontal: bool,
}

impl Widget for AxisX {
    type Body = AxisXBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE.glyph_run(MAX_X_LABELS as u32 * X_LABEL_BYTES),
            ..MountSpec::new(kinds::AXIS_X).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> AxisXBody {
        AxisXBody {
            shown: RefCell::new(XLabels::EMPTY),
        }
    }
}

/// A shown category label: where it starts along the axis, its text, its
/// width, and how long it is along the axis (its width under a vertical
/// chart, its line down a horizontal one's left).
#[derive(Clone, Copy)]
pub(crate) struct XLabel {
    pub(crate) at: f32,
    text: DateText,
    width: f32,
    #[cfg_attr(
        not(any(test, feature = "testing")),
        expect(dead_code, reason = "read by the tests' gap checks")
    )]
    pub(crate) along: f32,
}

/// The labels the axis's Measure chose and placed, for its Paint.
#[derive(Clone, Copy)]
pub(crate) struct XLabels {
    labels: [XLabel; MAX_X_LABELS],
    count: u8,
    /// How many times Measure widened the centred stride for its labels to
    /// clear (for the tests only).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) widened: u8,
}

impl XLabels {
    const EMPTY: Self = Self {
        labels: [XLabel {
            at: 0.0,
            text: DateText::EMPTY,
            width: 0.0,
            along: 0.0,
        }; MAX_X_LABELS],
        count: 0,
        #[cfg(any(test, feature = "testing"))]
        widened: 0,
    };

    /// The labels shown, in order along the axis.
    pub(crate) fn shown(&self) -> &[XLabel] {
        &self.labels[..usize::from(self.count)]
    }
}

/// The category axis's body.
pub(crate) struct AxisXBody {
    shown: RefCell<XLabels>,
}

impl AxisXBody {
    /// The labels its last Measure placed.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn placed(&self) -> XLabels {
        *self.shown.borrow()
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

/// The stride at which labels `longest` long clear one another by `gap` at
/// `pitch` apart, centred: a multiple of `least`.
fn stride(longest: f32, gap: f32, pitch: f32, least: usize) -> usize {
    if pitch <= 0.0 {
        return usize::MAX;
    }
    let need = ((longest + gap) / pitch).ceil().max(1.0) as usize;
    need.div_ceil(least).max(1) * least
}

/// Where a label `long` along the axis starts under category `cat`:
/// centred on it at `pitch` a category, kept inside an axis `axis` long.
fn label_at(cat: usize, long: f32, pitch: f32, axis: f32) -> f32 {
    let centre = (cat as f32 + 0.5) * pitch;
    (centre - long / 2.0).clamp(0.0, (axis - long).max(0.0))
}

/// Lays out every `step`-th of the `held` labels (`least` categories
/// apart) at `pitch` a category, in an axis `axis` long, into `shown`; a
/// label's width and its length along the axis come from `measure`.
/// Returns whether each clears the one before it by `gap` where it is
/// drawn.
fn lay(
    shown: &mut XLabels,
    held: &[CatLabel],
    (step, least): (usize, usize),
    (pitch, axis, gap): (f32, f32, f32),
    loc: &Locale,
    mut measure: impl FnMut(&str) -> (f32, f32),
) -> bool {
    shown.count = 0;
    let (mut clear, mut end, mut year) = (true, f32::NEG_INFINITY, None);
    for (j, label) in held.iter().enumerate().step_by(step.max(1)) {
        let Some(slot) = shown.labels.get_mut(usize::from(shown.count)) else {
            break;
        };
        let this = year_of(label);
        let text = cat_text(label, j == 0 || this != year, loc);
        year = this;
        let (width, along) = measure(text.as_str());
        let at = label_at(j * least, along, pitch, axis);
        clear &= at >= end + gap;
        end = at + along;
        *slot = XLabel {
            at,
            text,
            width,
            along,
        };
        shown.count += 1;
    }
    clear
}

impl Body for AxisXBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let axis = rd.widget::<AxisX>();
        let c = cx.constraints();
        let cats = rd.memo(rd.state(axis.st).cat_axis());
        let loc = rd.locale();
        let mut shown = self.shown.borrow_mut();
        shown.count = 0;
        #[cfg(any(test, feature = "testing"))]
        {
            shown.widened = 0;
        }
        let (n, held) = (cats.count(), cats.held());
        let horizontal = axis.horizontal;
        let length = if horizontal {
            c.max.height
        } else {
            c.max.width
        };
        if held.is_empty() || length.is_nan() || length <= 0.0 {
            return c.constrain(if horizontal { c.min } else { c.max });
        }
        let pitch = length / n as f32;
        let style = axis.text;
        // Only the held labels, every `least`-th, can show; measure those.
        let least = cats.least();
        let years = held.first().map(year_of) != held.last().map(year_of);
        let mut widest = 0.0_f32;
        for (j, label) in held.iter().enumerate() {
            let text = cat_text(label, j == 0 || years, loc);
            widest = widest.max(cx.text(text.as_str(), style).size.width);
        }
        let line = cx.text("0", style).size.height;
        let (longest, gap) = if horizontal {
            (line, LINE_GAP)
        } else {
            (widest, X_LABEL_GAP)
        };
        // The least stride whose labels clear one another where they are
        // drawn: the end labels' shift inside the axis can take a gap the
        // centred stride counted on. A stride past the last category shows
        // the first label alone, which always clears.
        let mut k = stride(longest, gap, pitch, least);
        while !lay(
            &mut shown,
            held,
            (k / least, least),
            (pitch, length, gap),
            loc,
            |text| {
                let width = cx.text(text, style).size.width;
                (width, if horizontal { line } else { width })
            },
        ) && k < n
        {
            k = k.saturating_add(least);
            #[cfg(any(test, feature = "testing"))]
            {
                shown.widened = shown.widened.saturating_add(1);
            }
        }
        if horizontal {
            let widest = (shown.shown().iter()).fold(0.0_f32, |w, label| w.max(label.width));
            return c.constrain(Size::new((widest + 2.0 * X_GAP).ceil(), c.max.height));
        }
        c.constrain(c.max)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let axis = rd.widget::<AxisX>();
        // Measure's reads, so a change of either repaints what it laid out.
        let _ = rd.memo(rd.state(axis.st).cat_axis());
        let _ = rd.locale();
        let size = cx.size();
        let shown = self.shown.get_mut();
        let ink = paint(axis.look, Role::AxisText);
        if axis.horizontal {
            // Right-aligned beside the bars.
            let right = Align2::new(Align::Max, Align::Min);
            let x = size.width - X_GAP;
            for label in shown.shown() {
                cx.text_str_unbounded([x, label.at], label.text.as_str(), axis.text, right, ink);
            }
            return;
        }
        let top = Align2::new(Align::Min, Align::Min);
        for label in shown.shown() {
            cx.text_str_unbounded([label.at, X_GAP], label.text.as_str(), axis.text, top, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{X_LABEL_GAP, label_at, stride};

    #[test]
    fn the_stride_is_the_least_that_clears() {
        let g = X_LABEL_GAP;
        // 40-point labels need 48 points: 1 at a 50-point pitch, 2 at 30.
        assert_eq!(stride(40.0, g, 50.0, 1), 1);
        assert_eq!(stride(40.0, g, 30.0, 1), 2);
        assert_eq!(stride(40.0, g, 10.0, 1), 5);
        // A multiple of the least.
        assert_eq!(stride(40.0, g, 10.0, 2), 6);
        assert_eq!(stride(1.0, g, 100.0, 3), 3);
        assert_eq!(stride(1.0, g, 0.0, 1), usize::MAX);
        // Lines of 16 points clear by 2 at a 9-point pitch every other.
        assert_eq!(stride(16.0, 2.0, 9.0, 1), 2);
    }

    #[test]
    fn a_label_stays_inside_the_axis() {
        // Centred where it fits.
        assert_eq!(label_at(1, 20.0, 30.0, 300.0), 35.0);
        // The first and the last shift inside.
        assert_eq!(label_at(0, 52.0, 30.0, 300.0), 0.0);
        assert_eq!(label_at(9, 52.0, 30.0, 300.0), 248.0);
        // Wider than the axis: at its start.
        assert_eq!(label_at(0, 400.0, 30.0, 300.0), 0.0);
    }
}
