//! What the pointer is over in a chart ([`Hover`]), and what a click on a
//! bar runs ([`OnPick`]).
//!
//! The plot takes the pointer. A move runs its hit test and writes the
//! hover cell, which skips an equal value: a pointer that moves inside one
//! bar writes nothing, so nothing runs. The readout draws from the cell
//! alone, in the overlay band; while it is empty the readout reads nothing
//! else and draws nothing.
//!
//! **A hover that goes stale.** After a scroll, a resize or a data change
//! under a still pointer, no move comes. So the plot keeps, beside the hit,
//! a stamp: which chart wrote it, the plot's size and the data's category
//! and stack counts. That chart's readout draws only while the stamp
//! matches its plot as it is: a resize, or data that shrinks, under a still
//! pointer hides it until the next move. A value that changes under a
//! still pointer keeps it, with the new value. A wheel over the plot clears
//! the cell and passes on, so the page still scrolls.
//!
//! **Charts that share a cell.** Another chart reading the cell shows the
//! hovered category while its data has it, whatever its plot's size and
//! stacks: its card lists every stack of that category, so the stack under
//! the pointer means nothing there.
//!
//! **What the readout reads.** It draws from `Hover::shown`: the
//! pointer's hit without the stack under it, so a move from one segment of
//! a stacked bar to the next repaints nothing. The cell keeps the stack,
//! for the app and the pick.

use kui_core::layout::Size;
use kui_core::phase::{Action, ErasedStateId, Lease};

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
    stamp: Stamp,
}

impl Hover {
    /// Over nothing.
    pub const NONE: Self = Self {
        at: None,
        stamp: Stamp::NONE,
    };

    /// A hover an app sets: the readout shows `hit` while the data has its
    /// category (and its stack, when it names one), whatever the plot's
    /// size.
    #[must_use]
    pub const fn of(hit: Hit) -> Self {
        Self {
            at: Some(hit),
            stamp: Stamp::NONE,
        }
    }

    /// The pointer's hover over a plot stamped `stamp`.
    pub(crate) const fn pointer(at: Option<Hit>, stamp: Stamp) -> Self {
        match at {
            Some(_) => Self { at, stamp },
            None => Self::NONE,
        }
    }

    /// What a readout draws from: a pointer's hit without the stack under
    /// it (the card lists every stack, so a move from one segment to the
    /// next changes nothing it draws); an app's as it was set.
    #[must_use]
    pub(crate) fn shown(self) -> Self {
        match self.at {
            Some(hit) if self.stamp.writer.is_some() => Self {
                at: Some(Hit {
                    series: None,
                    ..hit
                }),
                ..self
            },
            _ => self,
        }
    }

    /// What to show over a plot as it is now (`now`, stamped with its
    /// chart): the hit, when the data still has it and, for the chart whose
    /// plot made it, the plot is as it was. Another chart's hit shows on
    /// its category alone; an app's while the data holds its stack too.
    pub(crate) fn current(&self, now: Stamp) -> Option<Hit> {
        let hit = self.at?;
        let ok = hit.index < now.cats
            && match self.stamp.writer {
                None => hit.series.is_none_or(|s| s < now.stacks),
                Some(writer) if Some(writer) == now.writer => self.stamp == now,
                Some(_) => true,
            };
        ok.then_some(hit)
    }
}

/// A hover's stamp: the chart whose plot made it, the plot's size and the
/// data's counts then; no chart and zero for an app's.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Stamp {
    pub(crate) writer: Option<ErasedStateId>,
    pub(crate) size: [f32; 2],
    pub(crate) cats: u32,
    pub(crate) stacks: u32,
}

impl Stamp {
    /// No stamp: an app's hover.
    pub(crate) const NONE: Self = Self {
        writer: None,
        size: [0.0; 2],
        cats: 0,
        stacks: 0,
    };

    /// The stamp of chart `writer`'s plot, `size` big over `cats`
    /// categories by `stacks`.
    pub(crate) fn of(writer: ErasedStateId, size: Size, cats: usize, stacks: usize) -> Self {
        Self {
            writer: Some(writer),
            size: [size.width, size.height],
            cats: u32::try_from(cats).unwrap_or(u32::MAX),
            stacks: u32::try_from(stacks).unwrap_or(u32::MAX),
        }
    }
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
    use kui_core::phase::{Config, Phases};
    use kui_widgets::ScrollState;

    use super::*;

    /// Two charts' ids, from a window with no root.
    fn writers() -> [ErasedStateId; 2] {
        let mut phases = Phases::unrooted(Config::default(), || {}, |_| {});
        let mut lease = phases.lease();
        [(); 2].map(|()| lease.insert_state(ScrollState::new).erased())
    }

    fn stamp(writer: ErasedStateId, w: f32, cats: u32, stacks: u32) -> Stamp {
        Stamp {
            writer: Some(writer),
            size: [w, 100.0],
            cats,
            stacks,
        }
    }

    #[test]
    fn a_pointer_hover_shows_only_over_its_own_plot() {
        let [me, _] = writers();
        let hit = Hit {
            index: 3,
            series: Some(1),
        };
        let h = Hover::pointer(Some(hit), stamp(me, 200.0, 12, 4));
        assert_eq!(h.current(stamp(me, 200.0, 12, 4)), Some(hit));
        // A resize, fewer categories, another stack count: stale.
        assert_eq!(h.current(stamp(me, 204.0, 12, 4)), None);
        assert_eq!(h.current(stamp(me, 200.0, 11, 4)), None);
        assert_eq!(h.current(stamp(me, 200.0, 12, 3)), None);
        // Nothing under the pointer is the one empty hover.
        assert_eq!(Hover::pointer(None, stamp(me, 200.0, 12, 4)), Hover::NONE);
    }

    #[test]
    fn another_chart_shows_a_pointer_hover_on_its_category() {
        let [me, other] = writers();
        let hit = Hit {
            index: 3,
            series: Some(5),
        };
        let h = Hover::pointer(Some(hit), stamp(me, 200.0, 12, 8));
        // Another size, and fewer stacks than the one under the pointer.
        assert_eq!(h.current(stamp(other, 340.0, 12, 2)), Some(hit));
        assert_eq!(h.current(stamp(other, 340.0, 4, 2)), Some(hit));
        assert_eq!(h.current(stamp(other, 340.0, 3, 2)), None, "no category 3");
    }

    #[test]
    fn a_readout_draws_a_pointer_hover_without_its_stack() {
        let [me, _] = writers();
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
        let [me, _] = writers();
        let h = Hover::of(Hit {
            index: 3,
            series: Some(1),
        });
        assert!(h.current(stamp(me, 10.0, 4, 2)).is_some());
        assert!(h.current(stamp(me, 999.0, 4, 2)).is_some());
        assert_eq!(h.current(stamp(me, 10.0, 3, 2)), None, "no category 3");
        assert_eq!(h.current(stamp(me, 10.0, 4, 1)), None, "no stack 1");
    }
}
