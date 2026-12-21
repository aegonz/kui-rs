//! The legend: one entry a stack, its colour's swatch and its name; with
//! [`Legend::toggles`], each name a toggle that hides the stack or shows
//! it again.
//!
//! The entries are ordinary widgets (a [`Toggle`](kui_widgets::Toggle) or
//! a [`Label`](kui_widgets::Label) each), so a toggling entry takes the
//! keyboard's Tab rule as every control does. Which stacks are hidden is
//! view state ([`Hidden`](crate::Hidden)), held in the chart's own state,
//! not undoable and not kept, unless the app hands the chart a cell for it
//! ([`BarChart::hidden`](crate::BarChart::hidden)), which outlives the
//! chart and which charts may share. In the chart's own state:
//! - a chart named over another cell (a rebind) shows every stack again;
//! - new data written into the same cell keeps the toggles while its
//!   stack list is the same; a write that changes the list (a name, their
//!   order, or how many there are, among the first [`MAX_ENTRIES`]) shows
//!   every stack, as the toggles name positions in the list. The toggles
//!   belong to the list they were pressed over: data that returns to it
//!   hides the same stacks again, and a press over another list starts
//!   afresh.
//!
//! A hidden stack draws nothing and leaves the ticks, so the value axis
//! fits what shows.
//!
//! The names are the stacks' labels as the locale writes them, made into
//! shared text once and kept while the text stays: the legend builds
//! again only when a stack is toggled, a stack's label changes or the
//! locale does, and then allocates only for a name whose text changed.

use std::sync::Arc;

use kui_core::cells::Local;
use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, BuildCx, Lens, MeasureCx, PaintCx, PlaceCx, Rd, State, StateId, lane};
use kui_locale::{DateText, Locale};
use kui_records::KindId;
use kui_text::StyleId;
use kui_widgets::{Label, Text, Toggle, Ui, Widget, WidgetProps};

use crate::chart::{ChartState, Flip, Hidden, hidden_of, list_of};
use crate::data::shown;
use crate::roles::{SOFT_ALPHA, series_paint, with_alpha};
use crate::{CatLabel, kinds, labels};

/// The most entries a legend shows: one a stack, the first 16.
pub const MAX_ENTRIES: usize = 16;

/// The side of an entry's swatch, in points.
pub const SWATCH: f32 = 10.0;

/// The space between two entries in a row, in points.
pub(crate) const ENTRY_GAP: f32 = 12.0;

/// The space between wrapped legend rows, in points.
pub(crate) const ROW_GAP: f32 = 6.0;

/// The space between a swatch and its name, in points.
pub(crate) const SWATCH_GAP: f32 = 6.0;

/// The space between the chart and its legend, in points.
pub(crate) const LEGEND_GAP: f32 = 8.0;

/// A chart's legend ([`crate::BarChart::legend`]), wrapped into rows under it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Legend {
    toggles: bool,
}

impl Legend {
    /// Entries that hide their stack, or show it again, when pressed.
    #[must_use]
    pub const fn toggles() -> Self {
        Self { toggles: true }
    }

    /// Entries that only name their stack.
    #[must_use]
    pub const fn names() -> Self {
        Self { toggles: false }
    }

    /// Whether its entries toggle their stack.
    #[must_use]
    pub const fn is_toggles(self) -> bool {
        self.toggles
    }
}

/// A stack's swatch: a small square of its colour, soft while the stack is
/// hidden.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Swatch {
    pub(crate) stack: u8,
    pub(crate) over_under: bool,
    pub(crate) hidden: bool,
}

impl Widget for Swatch {
    type Body = SwatchBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, 1),
            ..MountSpec::new(kinds::SWATCH).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> SwatchBody {
        SwatchBody
    }
}

/// The swatch's body.
pub(crate) struct SwatchBody;

impl Body for SwatchBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(SWATCH, SWATCH))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let swatch = rd.widget::<Swatch>();
        let room = cx.size();
        let side = SWATCH.min(room.width).min(room.height);
        let y = ((room.height - side) / 2.0).max(0.0);
        let ink = series_paint(swatch.look, swatch.stack, swatch.over_under);
        let ink = if swatch.hidden {
            with_alpha(ink, SOFT_ALPHA)
        } else {
            ink
        };
        cx.fill_rect([0.0, y, side, y + side], ink);
    }
}

/// A chart's legend bar: one entry a stack, its swatch and its toggle or
/// label (a hidden stack keeps its entry, its swatch soft), wrapped into
/// rows within the chart's width. A resize wraps them again and allocates
/// nothing.
pub(crate) struct LegendBar<S> {
    pub(crate) st: StateId<ChartState>,
    pub(crate) app_hidden: Option<Lens<S, Local<Hidden>>>,
    pub(crate) text: StyleId,
    pub(crate) legend: Legend,
    pub(crate) over_under: bool,
}

impl<S> PartialEq for LegendBar<S> {
    fn eq(&self, other: &Self) -> bool {
        self.st == other.st
            && self.app_hidden == other.app_hidden
            && self.text == other.text
            && self.legend == other.legend
            && self.over_under == other.over_under
    }
}

impl<S: State> Widget for LegendBar<S> {
    type Body = LegendBarBody<S>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::LEGEND)
    }

    fn make() -> LegendBarBody<S> {
        LegendBarBody {
            names: Names::default(),
            _state: std::marker::PhantomData,
        }
    }
}

/// Wraps entries of `sizes` into rows at most `max_w` wide, each row centred
/// in that width (in the widest row's with no bound): the rows' size
/// together, and each entry's `[x, y]`.
fn wrap_entries(sizes: &[Size], max_w: f32) -> (Size, [[f32; 2]; MAX_ENTRIES]) {
    let count = sizes.len().min(MAX_ENTRIES);
    let mut at = [[0.0; 2]; MAX_ENTRIES];
    if count == 0 {
        return (Size::ZERO, at);
    }
    let mut rows = [(0_usize, 0_usize, 0.0_f32, 0.0_f32); MAX_ENTRIES];
    let mut row_count = 0_usize;
    let mut row_start = 0_usize;
    let mut row_w = 0.0_f32;
    let mut row_h = 0.0_f32;
    let mut row_len = 0_usize;
    for (i, &s) in sizes[..count].iter().enumerate() {
        if row_len > 0 && row_w + ENTRY_GAP + s.width > max_w {
            rows[row_count] = (row_start, i, row_w, row_h);
            row_count += 1;
            row_start = i;
            row_w = s.width;
            row_h = s.height;
            row_len = 1;
        } else {
            if row_len > 0 {
                row_w += ENTRY_GAP;
            }
            row_w += s.width;
            row_h = row_h.max(s.height);
            row_len += 1;
        }
    }
    if row_len > 0 {
        rows[row_count] = (row_start, count, row_w, row_h);
        row_count += 1;
    }
    let widest = rows[..row_count]
        .iter()
        .map(|r| r.2)
        .fold(0.0_f32, f32::max);
    let total_h: f32 = rows[..row_count].iter().map(|r| r.3).sum::<f32>()
        + row_count.saturating_sub(1) as f32 * ROW_GAP;
    let avail = if max_w.is_finite() { max_w } else { widest };
    let mut y = 0.0_f32;
    for &(start, end, rw, rh) in &rows[..row_count] {
        let mut x = ((avail - rw) / 2.0).max(0.0);
        for (pos, size) in at[start..end].iter_mut().zip(&sizes[start..end]) {
            let ey = y + ((rh - size.height) / 2.0).max(0.0);
            *pos = [x, ey];
            x += size.width + ENTRY_GAP;
        }
        y += rh + ROW_GAP;
    }
    (Size::new(widest, total_h), at)
}

/// The legend bar's body.
pub(crate) struct LegendBarBody<S> {
    names: Names,
    _state: std::marker::PhantomData<fn(&S)>,
}

impl<S: State> Body for LegendBarBody<S> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let bar = rd.widget::<LegendBar<S>>();
        let state = rd.state(bar.st);
        let names = *rd.memo(state.stack_names());
        let list = list_of(names.labels());
        let hidden = hidden_of::<S, _>(rd, bar.st).over(names.labels());
        let loc = rd.locale();
        let mut ui = Ui::new(cx.kids(), rd, bar.look);
        for (k, label) in names.labels().iter().enumerate() {
            let name = Text::shared(self.names.name(k, label, loc));
            let on = shown(k, hidden);
            let swatch = Swatch {
                stack: k as u8,
                over_under: bar.over_under,
                hidden: !on,
            };
            ui.keyed(k as u64, |ui| {
                ui.row().gap(SWATCH_GAP).center().show(|ui| {
                    ui.add(swatch);
                    if bar.legend.is_toggles() {
                        let flip = Flip::new(bar.st, bar.app_hidden, k as u8, list);
                        ui.add(Toggle::labeled(on, name, bar.text, flip));
                    } else {
                        ui.add(Label::text(name, bar.text));
                    }
                });
            });
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let child_c = Constraints {
            min: Size::ZERO,
            max: Size::new(f32::INFINITY, c.max.height),
        };
        let mut sizes = [Size::ZERO; MAX_ENTRIES];
        let mut count = 0_usize;
        let mut next = cx.first_child();
        while let Some(child) = next {
            if count < MAX_ENTRIES {
                sizes[count] = cx.measure(child, child_c);
                count += 1;
            }
            next = cx.next_sibling(child);
        }
        let rows = wrap_entries(&sizes[..count], c.max.width).0;
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            rows.width
        };
        c.constrain(Size::new(width, rows.height))
    }

    /// Wraps again, from the sizes the entries took, within the width the
    /// bar took, which is the one its Measure wrapped within: the same rows.
    /// Measure keeps nothing for it: a parent may ask the chart's size under
    /// another width and not take it.
    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut entries = [None; MAX_ENTRIES];
        let mut sizes = [Size::ZERO; MAX_ENTRIES];
        let mut count = 0_usize;
        let mut next = cx.first_child();
        while let Some(child) = next {
            if count < MAX_ENTRIES {
                entries[count] = Some(child);
                sizes[count] = cx.child_size(child);
                count += 1;
            }
            next = cx.next_sibling(child);
        }
        let (_, at) = wrap_entries(&sizes[..count], cx.size().width);
        for (child, [x, y]) in entries.iter().flatten().zip(at) {
            cx.place(*child, x, y);
        }
    }
}

/// The legend's names, made into shared text once a text.
#[derive(Default)]
pub(crate) struct Names {
    held: Vec<(DateText, Arc<str>)>,
}

impl Names {
    /// Stack `k`'s name, `label` as `loc` writes it: the one held while its
    /// text is the same, else made anew. Called for `k` from 0 up.
    pub(crate) fn name(&mut self, k: usize, label: &CatLabel, loc: &Locale) -> Arc<str> {
        let text = labels::cat(label, loc);
        if let Some((held, name)) = self.held.get(k)
            && *held == text
        {
            return Arc::clone(name);
        }
        let name: Arc<str> = Arc::from(text.as_str());
        if let Some(slot) = self.held.get_mut(k) {
            *slot = (text, Arc::clone(&name));
        } else {
            self.held.push((text, Arc::clone(&name)));
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entries wrap into rows within `max_w`, stay in stack order, and an
    /// overwide single entry clamps its origin to `x = 0.0` instead of negative.
    #[test]
    fn wrap_entries_keeps_order_and_clamps_overwide_entry() {
        let sizes = [Size::new(100.0, 20.0); 5];
        // 250 fits 2 per row (100 + 12 + 100 = 212 <= 250; 3 would be 324).
        let (total, at) = wrap_entries(&sizes, 250.0);
        assert!((total.width - 212.0).abs() < 0.01);
        assert!((total.height - (3.0 * 20.0 + 2.0 * ROW_GAP)).abs() < 0.01);
        assert!(at[0][0] < at[1][0]);
        assert!(at[2][1] > at[0][1]);
        assert!(at[4][1] > at[2][1]);
        assert_eq!((at[0][0], at[4][0]), (19.0, 75.0), "each row is centred");
        let (one, _) = wrap_entries(&sizes, f32::INFINITY);
        assert_eq!(
            one,
            Size::new(5.0 * 100.0 + 4.0 * ENTRY_GAP, 20.0),
            "one row"
        );
        // Overwide single entry clamps to x >= 0.
        let wide = [Size::new(300.0, 20.0)];
        let (_, wide_at) = wrap_entries(&wide, 200.0);
        assert_eq!(wide_at[0][0], 0.0);
    }
}
