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

use kui_core::layout::Size;
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_locale::{DateText, Locale};
use kui_records::KindId;
use kui_widgets::{Widget, WidgetProps};

use crate::roles::{SOFT_ALPHA, series_paint, with_alpha};
use crate::{CatLabel, kinds, labels};

/// The most entries a legend shows: one a stack, the first 16.
pub const MAX_ENTRIES: usize = 16;

/// The side of an entry's swatch, in points.
pub const SWATCH: f32 = 10.0;

/// The space between two entries, in points.
pub(crate) const ENTRY_GAP: f32 = 12.0;

/// The space between a swatch and its name, in points.
pub(crate) const SWATCH_GAP: f32 = 6.0;

/// The space between the chart and its legend, in points.
pub(crate) const LEGEND_GAP: f32 = 8.0;

/// A chart's legend ([`crate::BarChart::legend`]), in a row under it.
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
