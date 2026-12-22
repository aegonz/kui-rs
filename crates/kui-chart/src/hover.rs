//! What the pointer is over in a chart ([`Hover`]), and what a click on a
//! bar runs ([`OnPick`]).
//!
//! The plot takes the pointer. A move runs its hit test and writes the
//! hover cell, which skips an equal value: a pointer that moves inside one
//! bar writes nothing, so nothing runs. The readout draws from the cell
//! alone, in the overlay band; while it is empty the readout reads nothing
//! else and draws nothing.
//!
//! **A hover that goes stale.** After a resize or a data change under a
//! still pointer, no move comes. So the plot keeps, beside the hit, a
//! stamp: which chart wrote it, the plot's size and the data's category
//! and stack counts. A readout draws only while the stamp matches that
//! plot as it is: a resize, or another number of categories or stacks,
//! under a still pointer hides it until the plot is as it was, or the next
//! move. A value that changes under a still pointer keeps it, with the new
//! value, and so does a plot that only moved. A wheel over the plot clears
//! the cell and passes on, so the page still scrolls.
//!
//! **Charts that share a cell.** Another chart reading the cell shows the
//! hovered category while its data has it, whatever its own plot's size
//! and stacks: its card lists every stack of that category, so the stack
//! under the pointer means nothing there. It hides it when the chart that
//! made it does, in the same frame: a chart with the app's cell keeps its
//! plot's size in its own state as Place gives it, and every readout on
//! the cell, that chart's own included, holds the stamp against that size
//! and that chart's data in its Paint. Only events write the app's cell:
//! a frame leaves it, and so the app's own readers of it, alone.
//!
//! Two cases are a frame late, or as late as a drag that holds the pointer
//! lasts. When the chart that made it unmounts, a
//! reader that does not repaint keeps its card until the plot is told that
//! the pointer left, which clears the cell (F-1334). When it is put to
//! sleep, on a page that is hidden, its Place does not run, and the same
//! event after that frame clears the cell.
//!
//! **What the readout reads.** It draws from `Hover::shown`: the
//! pointer's hit without the stack under it, so a move from one segment of
//! a stacked bar to the next repaints nothing. The cell keeps the stack,
//! for the app and the pick.

use kui_core::layout::Size;
use kui_core::phase::{Action, Lease, StateId};

use crate::Cats;
use crate::chart::ChartState;

/// What the pointer is over in a bar chart: a category, and the bar under
/// the pointer when there is one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Hit {
    /// The category whose slot holds the pointer.
    pub index: u32,
    /// The stack whose bar is under the pointer, if one is.
    pub series: Option<u32>,
}

/// A chart's hover: what the pointer is over, if anything.
///
/// A chart owns one unless the app hands it a cell of its own
/// ([`crate::BarChart::hover`]): then the app reads what the pointer is
/// over, and may set a hover itself ([`Self::of`]), to show a category's
/// readout from elsewhere (a table row, a key).
///
/// To hand what one cell holds to another, to pin it there say, set
/// [`Self::of`] its hit: copied whole, a hover still follows the plot whose
/// pointer made it, and nothing clears the copy.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Hover {
    /// What the pointer is over; `None` when it is over no category or
    /// out of the plot.
    ///
    /// An app reading its own cell reads what was last written: after a
    /// resize, or data that shrinks, under a still pointer, no move comes,
    /// so it may hold a hit the plot no longer has there, or a stack the
    /// data no longer holds. The charts show it only while it holds; the
    /// next move writes it afresh.
    pub at: Option<Hit>,
    /// The plot whose pointer made it; `None` for one the app set.
    made: Option<Stamp>,
}

impl Hover {
    /// Over nothing.
    pub const NONE: Self = Self {
        at: None,
        made: None,
    };

    /// A hover an app sets: the readout shows `hit` while the data has its
    /// category (and its stack, when it names one), whatever the plot's
    /// size.
    #[must_use]
    pub const fn of(hit: Hit) -> Self {
        Self {
            at: Some(hit),
            made: None,
        }
    }

    /// The pointer's hover over a plot stamped `stamp`.
    pub(crate) const fn pointer(at: Option<Hit>, stamp: Stamp) -> Self {
        match at {
            Some(_) => Self {
                at,
                made: Some(stamp),
            },
            None => Self::NONE,
        }
    }

    /// What a readout draws from: a pointer's hit without the stack under
    /// it (the card lists every stack, so a move from one segment to the
    /// next changes nothing it draws); an app's as it was set.
    #[must_use]
    pub(crate) fn shown(self) -> Self {
        match self.at {
            Some(hit) if self.made.is_some() => Self {
                at: Some(Hit {
                    series: None,
                    ..hit
                }),
                ..self
            },
            _ => self,
        }
    }

    /// The chart whose plot made it; none for an app's.
    pub(crate) fn writer(&self) -> Option<StateId<ChartState>> {
        self.made.map(|stamp| stamp.writer)
    }

    /// What to show over data of `cats` categories by `stacks`: the hit,
    /// when the data still has its category and the plot that made it is
    /// as it was (`plot`: its stamp now; none for a chart that is gone). An
    /// app's shows while the data holds its stack too.
    pub(crate) fn current(&self, [cats, stacks]: [u32; 2], plot: Option<Stamp>) -> Option<Hit> {
        let hit = self.at?;
        let ok = hit.index < cats
            && match self.made {
                None => hit.series.is_none_or(|s| s < stacks),
                Some(_) => plot == self.made,
            };
        ok.then_some(hit)
    }
}

/// A pointer hover's stamp: the chart whose plot made it, the plot's size
/// and the data's counts then.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Stamp {
    pub(crate) writer: StateId<ChartState>,
    pub(crate) size: [f32; 2],
    pub(crate) cats: u32,
    pub(crate) stacks: u32,
}

impl Stamp {
    /// The stamp of chart `writer`'s plot, `size` big over `data`.
    pub(crate) fn of(writer: StateId<ChartState>, size: Size, data: &Cats) -> Self {
        let [cats, stacks] = counts(data);
        Self {
            writer,
            size: [size.width, size.height],
            cats,
            stacks,
        }
    }
}

/// How many categories and stacks `data` has.
pub(crate) fn counts(data: &Cats) -> [u32; 2] {
    [data.cats().len(), data.stacks().len()].map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// A click on a bar: its category and stack.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Pick {
    /// The bar's category.
    pub cat: u32,
    /// The bar's stack.
    pub stack: u32,
}

/// What a click on a bar runs ([`crate::BarChart::on_pick`]): an
/// [`Action`] whose argument is the [`Pick`], or `()` for nothing.
pub trait OnPick: Copy + PartialEq + Send + 'static {
    /// Whether it runs anything. A chart with no readout and no pick takes
    /// no pointer, so a click reaches what is under it.
    const RUNS: bool = true;

    /// Run it with `pick`, through the window's lease.
    fn pick(&self, lease: &mut Lease<'_>, pick: Pick);
}

impl OnPick for () {
    const RUNS: bool = false;

    fn pick(&self, _lease: &mut Lease<'_>, _pick: Pick) {}
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> OnPick for Action<S, M, Pick> {
    fn pick(&self, lease: &mut Lease<'_>, pick: Pick) {
        lease.fire(self, pick);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart::two_states;

    fn stamp(writer: StateId<ChartState>, w: f32, cats: u32, stacks: u32) -> Stamp {
        Stamp {
            writer,
            size: [w, 100.0],
            cats,
            stacks,
        }
    }

    #[test]
    fn a_pointer_hover_shows_while_its_plot_is_as_it_was() {
        let [me, other] = two_states();
        let hit = Hit {
            index: 3,
            series: Some(1),
        };
        let made = stamp(me, 200.0, 12, 4);
        let h = Hover::pointer(Some(hit), made);
        assert_eq!(h.writer(), Some(me));
        assert_eq!(h.current([12, 4], Some(made)), Some(hit));
        // A resize, fewer categories, another stack count: stale.
        assert_eq!(h.current([12, 4], Some(stamp(me, 204.0, 12, 4))), None);
        assert_eq!(h.current([12, 4], Some(stamp(me, 200.0, 11, 4))), None);
        assert_eq!(h.current([12, 4], Some(stamp(me, 200.0, 12, 3))), None);
        // A chart that is gone, and another chart's plot.
        assert_eq!(h.current([12, 4], None), None);
        assert_eq!(h.current([12, 4], Some(stamp(other, 200.0, 12, 4))), None);
        // Nothing under the pointer is the one empty hover.
        assert_eq!(Hover::pointer(None, made), Hover::NONE);
    }

    #[test]
    fn another_chart_shows_a_pointer_hover_on_its_category() {
        let [me, _] = two_states();
        let hit = Hit {
            index: 3,
            series: Some(5),
        };
        let made = stamp(me, 200.0, 12, 8);
        let h = Hover::pointer(Some(hit), made);
        // Fewer stacks than the one under the pointer, and fewer categories.
        assert_eq!(h.current([12, 2], Some(made)), Some(hit));
        assert_eq!(h.current([4, 2], Some(made)), Some(hit));
        assert_eq!(h.current([3, 2], Some(made)), None, "no category 3");
    }

    #[test]
    fn a_readout_draws_a_pointer_hover_without_its_stack() {
        let [me, _] = two_states();
        let at = |series| Hit { index: 3, series };
        let low = Hover::pointer(Some(at(Some(0))), stamp(me, 200.0, 12, 8));
        let high = Hover::pointer(Some(at(Some(6))), stamp(me, 200.0, 12, 8));
        let above = Hover::pointer(Some(at(None)), stamp(me, 200.0, 12, 8));
        assert_ne!(low, high, "the cell keeps the stack");
        assert_eq!(low.shown(), high.shown());
        assert_eq!(low.shown(), above.shown());
        assert_eq!(low.shown().at, Some(at(None)));
        // An app's keeps the stack it names.
        assert_eq!(Hover::of(at(Some(6))).shown(), Hover::of(at(Some(6))));
        assert_eq!(Hover::NONE.shown(), Hover::NONE);
    }

    #[test]
    fn an_app_hover_shows_while_the_data_holds_it() {
        let h = Hover::of(Hit {
            index: 3,
            series: Some(1),
        });
        assert_eq!(h.writer(), None);
        assert!(h.current([4, 2], None).is_some());
        assert_eq!(h.current([3, 2], None), None, "no category 3");
        assert_eq!(h.current([4, 1], None), None, "no stack 1");
    }
}
