//! [`BarChart`]: categories × stacks of exact amounts as bars, over a value
//! axis and a category axis.
//!
//! **Nodes.** The chart is a component that names one frame, keyed by its
//! data's cell and its target's, so a chart rebound to another cell mounts
//! afresh. The frame owns the chart's state ([`ChartState`], made at its
//! mount) and lays out the value axis, the plot, the category axis and the
//! legend: the value axis on the left and the categories under the plot,
//! or on a horizontal chart the categories on the left and the values
//! under it; the legend under both.
//!
//! **What runs.** The ticks are a memo of the data's extent, one tick set
//! for each count an axis can ask for; the category labels another. An
//! axis reads only those memos, the locale and its own size, so a value
//! that changes inside the same ticks repaints the plot alone: no Measure,
//! no Place, no axis. A resize lays out the frame and the axes and
//! repaints the plot; a scheme or palette switch runs nothing (every
//! colour is a palette slot); a locale change re-measures and repaints
//! each axis once.
//!
//! **Hover.** The plot takes the pointer and writes what is under it to
//! the hover cell ([`Hover`]) only when that changes; the readout, an
//! overlay root over the plot, draws the hovered category's card from the
//! cell, and nothing while it is empty ([`crate::hover`]).

use std::any::Any;
use std::cell::Cell as StdCell;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::layout::{Constraints, Size};
use kui_core::node::MountSpec;
use kui_core::numeric::Num;
use kui_core::phase::lane::Lane;
use kui_core::phase::{
    Body, BuildCx, InitCx, Lease, Lens, Marks, MeasureCx, Memo, PlaceCx, Rd, State, StateCx,
    StateId, lane,
};
use kui_locale::Fixed;
use kui_text::StyleId;
use kui_widgets::{Component, InlineText, OnToggle, Themed, Ui, Widget, WidgetProps};

use crate::axis::{AxisX, AxisY, MAX_X_LABELS};
use crate::hover::{Hover, OnPick, Stamp, counts};
use crate::kinds;
use crate::labels::Unit;
use crate::legend::{LEGEND_GAP, Legend, LegendBar, MAX_ENTRIES};
use crate::locale::Currency;
use crate::plot::{Cap, Plot};
use crate::readout::Readout;
use crate::ticks::{MAX_TARGET, MIN_TARGET, NiceTicks, PX_PER_INTERVAL, nice};
use crate::{CatLabel, Cats};

/// How a category's amounts stand.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Stack {
    /// On one another: positive amounts up from 0, negative ones down, in
    /// stack order.
    #[default]
    Stacked,
    /// Side by side, each from 0.
    Grouped,
}

impl Stack {
    /// Its index in [`ChartState`]'s tick memos.
    const fn index(self) -> usize {
        match self {
            Self::Stacked => 1,
            Self::Grouped => 0,
        }
    }
}

/// What the value axis counts, and so how its labels read.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ValueAxis {
    unit: Unit,
}

impl ValueAxis {
    /// Plain numbers (`1,250`).
    #[must_use]
    pub const fn number() -> Self {
        Self { unit: Unit::Number }
    }

    /// Money in `currency` (`$1,250`, `1.250 €`).
    #[must_use]
    pub const fn money(currency: Currency) -> Self {
        Self {
            unit: Unit::Money(currency),
        }
    }

    /// Ratios shown as percentages (`0.25` is `25%`).
    #[must_use]
    pub const fn percent() -> Self {
        Self {
            unit: Unit::Percent,
        }
    }

    /// Numbers in thousands and millions where the locale writes them so
    /// (`250K`, `1.25M`).
    #[must_use]
    pub const fn compact() -> Self {
        Self {
            unit: Unit::Compact,
        }
    }

    /// How its labels are written.
    #[must_use]
    pub const fn unit(self) -> Unit {
        self.unit
    }
}

impl Default for ValueAxis {
    fn default() -> Self {
        Self::number()
    }
}

/// A bar chart of a [`Cats`] in the app's state: each category's amounts
/// as bars, stacked or side by side, over a value axis whose ticks are
/// exact and a category axis of the categories' labels.
///
/// Under the plot, the category axis shows whole labels at the least
/// stride that clears, so named categories with long names thin out on a
/// narrow chart: draw those as [`Self::horizontal`] bars, where each
/// name down the left takes only a line's height, so far more show.
///
/// The data is read through a lens on a `Local<Cats>`: a write that keeps
/// the ticks repaints the plot alone. Every prop is compared, so a chart
/// named again with equal props runs nothing.
///
/// A chart named over another cell (its data's or its target's) mounts
/// afresh: a mount's work and a few allocations, once, and its legend
/// shows every stack again. A chart that follows a selection rebinds once
/// per change; to change what it shows every frame, write the shown data
/// into one cell instead ([`Cats::set_from`] within its capacity allocates
/// nothing and repaints the plot alone). Writing into one cell also keeps
/// the legend's toggles, while the stack list stays the same (see
/// [`Legend`]).
///
/// **Text styles** ([`Self::styles`]): the figures' style should be a
/// single-line numeric one (`.single_line().numeric()`), and the names'
/// single line with `TextOverflow::Visible`: so neither is cut to a width,
/// and a live resize shapes no text. The default is style 0 for both.
///
/// **Hover.** A pointer over a category shows its readout: the category,
/// each shown stack's exact amount, and their total when stacked, in a
/// card beside the bars ([`Self::readout`]). A click on a bar runs
/// [`Self::on_pick`]'s action with it. Neither moves a bar or lays
/// anything out.
pub struct BarChart<S, P = ()> {
    data: Lens<S, Local<Cats>>,
    target: Option<Lens<S, Local<Cats>>>,
    stack: Stack,
    axis: ValueAxis,
    horizontal: bool,
    over_under: bool,
    legend: Option<Legend>,
    figures: StyleId,
    text: StyleId,
    readout: bool,
    pick: P,
    hover: Option<Lens<S, Local<Hover>>>,
    hidden: Option<Lens<S, Local<Hidden>>>,
}

impl<S, P: Copy> Clone for BarChart<S, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, P: Copy> Copy for BarChart<S, P> {}

impl<S, P: PartialEq> PartialEq for BarChart<S, P> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
            && self.target == other.target
            && self.stack == other.stack
            && self.axis == other.axis
            && self.horizontal == other.horizontal
            && self.over_under == other.over_under
            && self.legend == other.legend
            && self.figures == other.figures
            && self.text == other.text
            && self.readout == other.readout
            && self.pick == other.pick
            && self.hover == other.hover
            && self.hidden == other.hidden
    }
}

impl<S: State> BarChart<S> {
    /// A stacked bar chart of `data`, its values plain numbers, with a
    /// readout and no pick.
    #[must_use]
    pub const fn new(data: Lens<S, Local<Cats>>) -> Self {
        Self {
            data,
            target: None,
            stack: Stack::Stacked,
            axis: ValueAxis::number(),
            horizontal: false,
            over_under: false,
            legend: None,
            figures: StyleId::at(0),
            text: StyleId::at(0),
            readout: true,
            pick: (),
            hover: None,
            hidden: None,
        }
    }
}

impl<S: State, P: OnPick> BarChart<S, P> {
    /// Stacked (the default) or grouped bars.
    #[must_use]
    pub const fn stack(mut self, stack: Stack) -> Self {
        self.stack = stack;
        self
    }

    /// What the value axis counts ([`ValueAxis::money`] and the others).
    #[must_use]
    pub const fn value_axis(mut self, axis: ValueAxis) -> Self {
        self.axis = axis;
        self
    }

    /// Bars that grow rightward: the categories down the left, at their
    /// widest name's width (a third of the chart at most), the values
    /// under the plot. The form for long names, such as spending by
    /// category.
    #[must_use]
    pub const fn horizontal(mut self) -> Self {
        self.horizontal = true;
        self
    }

    /// A target a category, drawn as a dashed line across its bars: the
    /// first stack of `target`, category for category (a budget against
    /// the spending). The value axis takes the targets in, so a line never
    /// falls outside the plot.
    #[must_use]
    pub const fn target(mut self, target: Lens<S, Local<Cats>>) -> Self {
        self.target = Some(target);
        self
    }

    /// With a target, show what is over and under it in their own colours
    /// (see the plot's doc): the series ramp then leaves those two out.
    #[must_use]
    pub const fn over_under(mut self, on: bool) -> Self {
        self.over_under = on;
        self
    }

    /// A legend under the chart: each stack's colour and name, the first
    /// [`MAX_ENTRIES`] of them, in rows as wide as the chart. The plot gives
    /// up the height they take.
    #[must_use]
    pub const fn legend(mut self, legend: Legend) -> Self {
        self.legend = Some(legend);
        self
    }

    /// The styles of the value labels (`figures`) and of the category
    /// labels and legend names (`text`); see the type's doc.
    #[must_use]
    pub const fn styles(mut self, figures: StyleId, text: StyleId) -> Self {
        self.figures = figures;
        self.text = text;
        self
    }

    /// Show the hovered category's readout (the default), or not. A chart
    /// with no readout and no pick takes no pointer.
    #[must_use]
    pub const fn readout(mut self, on: bool) -> Self {
        self.readout = on;
        self
    }

    /// Run `pick` when a bar is clicked: an `Action` whose argument is the
    /// bar's [`Pick`](crate::Pick) (to filter a table by the category, say).
    /// A click between bars runs nothing.
    #[must_use]
    pub fn on_pick<Q: OnPick>(self, pick: Q) -> BarChart<S, Q> {
        BarChart {
            data: self.data,
            target: self.target,
            stack: self.stack,
            axis: self.axis,
            horizontal: self.horizontal,
            over_under: self.over_under,
            legend: self.legend,
            figures: self.figures,
            text: self.text,
            readout: self.readout,
            pick,
            hover: self.hover,
            hidden: self.hidden,
        }
    }

    /// Keep the hover in the app's cell instead of the chart's own: the app
    /// reads what the pointer is over, and may set it ([`Hover::of`]).
    /// Charts that share one cell show one hover.
    #[must_use]
    pub const fn hover(mut self, cell: Lens<S, Local<Hover>>) -> Self {
        self.hover = Some(cell);
        self
    }

    /// Keep the stacks the legend hides in the app's cell instead of the
    /// chart's own, so they outlive the chart: a chart named over another
    /// data cell keeps them, and charts that share one cell hide the same
    /// stacks. The rule over another stack list holds ([`Hidden`]).
    #[must_use]
    pub const fn hidden(mut self, cell: Lens<S, Local<Hidden>>) -> Self {
        self.hidden = Some(cell);
        self
    }
}

impl<S: State, P: OnPick> Component for BarChart<S, P> {
    fn view(&self, ui: &mut Ui<'_>) {
        // The frame owns the state its memos read the data through: keyed
        // by the data's cell, the target's and the hidden stacks', a chart
        // named over another cell mounts anew.
        let state = self.data.state().erased();
        let data = ui.field(self.data).src();
        let target = self.target.map(|t| (ui.field(t).src(), t.state().erased()));
        let hidden = self.hidden.map(|h| (ui.field(h).src(), h.state().erased()));
        let hover = self.hover.map(|h| (ui.field(h).src(), h.state().erased()));
        let key = cell_key(data, state, target, [hidden, hover]);
        ui.keyed(key, |ui| {
            ui.add(Frame { chart: *self });
        });
    }
}

/// A cell and its state, erased.
type CellAt = (u32, kui_core::phase::ErasedStateId);

/// The frame's key for the data cell `src` in state `state`, the target's
/// cell, and the app's hidden stacks' and hover cells, if any.
fn cell_key(
    src: u32,
    state: kui_core::phase::ErasedStateId,
    target: Option<CellAt>,
    app: [Option<CellAt>; 2],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    src.hash(&mut h);
    state.hash(&mut h);
    target.hash(&mut h);
    app.hash(&mut h);
    h.finish()
}

/// A lens, erased to the state type its memos cannot name.
pub(crate) struct ErasedLens(Box<dyn Any + Send>);

/// The ticks of every count an axis can ask for, from [`MIN_TARGET`] to
/// [`MAX_TARGET`] intervals: an axis's length picks one, so a resize
/// reads the memo and computes nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TickSet([NiceTicks; TARGETS]);

/// How many tick counts a [`TickSet`] holds.
const TARGETS: usize = (MAX_TARGET - MIN_TARGET + 1) as usize;

/// The room a horizontal value axis gives each interval, in points: twice
/// a vertical one's, as its labels stand side by side.
pub(crate) const ACROSS_INTERVAL: f32 = 2.0 * PX_PER_INTERVAL;

impl TickSet {
    /// The ticks for an axis `length` long ([`crate::ticks::target_for`]),
    /// at [`ACROSS_INTERVAL`] an interval when `horizontal`.
    pub(crate) fn for_axis(&self, length: f32, horizontal: bool) -> &NiceTicks {
        let length = if horizontal {
            length * PX_PER_INTERVAL / ACROSS_INTERVAL
        } else {
            length
        };
        let target = crate::ticks::target_for(length);
        &self.0[usize::from(target - MIN_TARGET)]
    }
}

/// The category axis's input: how many categories there are, and the
/// labels it can show. It shows at most [`MAX_X_LABELS`], at a stride that
/// is a multiple of [`Self::least`], so it holds only the labels at those
/// multiples: a write that changes no held label changes nothing here.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct CatAxis {
    count: u32,
    held: [CatLabel; MAX_X_LABELS],
}

impl CatAxis {
    /// How many categories.
    pub(crate) const fn count(&self) -> usize {
        self.count as usize
    }

    /// The least stride the axis may show its labels at: one label in
    /// every `least`, so never more than [`MAX_X_LABELS`].
    pub(crate) const fn least(&self) -> usize {
        let least = self.count().div_ceil(MAX_X_LABELS);
        if least == 0 { 1 } else { least }
    }

    /// The labels held: category `j * least`'s at `j`.
    pub(crate) fn held(&self) -> &[CatLabel] {
        let n = self.count();
        if n == 0 {
            return &[];
        }
        &self.held[..=(n - 1) / self.least()]
    }
}

/// The legend's input: the stacks' labels, the first [`MAX_ENTRIES`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct StackNames {
    count: u8,
    labels: [CatLabel; MAX_ENTRIES],
}

impl StackNames {
    /// The labels.
    pub(crate) fn labels(&self) -> &[CatLabel] {
        &self.labels[..usize::from(self.count)]
    }
}

kui_core::state! {
    /// What a chart owns: its data's and target's lenses, the stacks its
    /// legend hides (or the app's cell for them), its hover, and the memos
    /// its axes and legend read.
    pub(crate) struct ChartState {
        data: Local<ErasedLens>,
        target: Local<Option<ErasedLens>>,
        hidden: Local<Hidden>,
        app_hidden: Local<Option<ErasedLens>>,
        hover: Local<Hover>,
        app_hover: Local<Option<ErasedLens>>,
        plot_size: Local<[f32; 2]>,
        shape: Memo<[u32; 2]>,
        held: Memo<bool>,
        shown: Memo<Hover>,
        ticks: [Memo<TickSet>; 2],
        cats: Memo<CatAxis>,
        unheld: Memo<Option<CatLabel>>,
        stacks: Memo<StackNames>,
        cap: Memo<Cap>,
    }
}

impl ChartState {
    /// The state of a chart over `data`, its target `target`.
    fn new<S: State, P: OnPick>(cx: &mut StateCx<'_, Self>, chart: &BarChart<S, P>) -> Self {
        Self {
            data: cx.local(ErasedLens(Box::new(chart.data))),
            target: cx.local(chart.target.map(|t| ErasedLens(Box::new(t)))),
            hidden: cx.local(Hidden::default()),
            app_hidden: cx.local(chart.hidden.map(|h| ErasedLens(Box::new(h)))),
            hover: cx.local(Hover::NONE),
            app_hover: cx.local(chart.hover.map(|h| ErasedLens(Box::new(h)))),
            plot_size: cx.local([0.0; 2]),
            shape: cx.memo(shape_of::<S>),
            held: cx.memo(held_of::<S>),
            shown: cx.memo(shown_of::<S>),
            ticks: [cx.memo(ticks_of::<S, false>), cx.memo(ticks_of::<S, true>)],
            cats: cx.memo(cats_of::<S>),
            unheld: cx.memo(unheld_of::<S>),
            stacks: cx.memo(stacks_of::<S>),
            cap: cx.memo(cap_of::<S>),
        }
    }

    /// The tick memo for `stack`.
    pub(crate) const fn tick_sets(&self, stack: Stack) -> &Memo<TickSet> {
        &self.ticks[stack.index()]
    }

    /// The category label memo.
    pub(crate) const fn cat_axis(&self) -> &Memo<CatAxis> {
        &self.cats
    }

    /// The memo of the hovered category's label when the category axis
    /// does not hold it ([`CatAxis::held`]), else `None`.
    pub(crate) const fn unheld_label(&self) -> &Memo<Option<CatLabel>> {
        &self.unheld
    }

    /// The stacks' label memo.
    pub(crate) const fn stack_names(&self) -> &Memo<StackNames> {
        &self.stacks
    }

    /// The chart's own hover cell.
    pub(crate) const fn hover_cell(&self) -> &Local<Hover> {
        &self.hover
    }

    /// The chart's own hover cell, to write.
    pub(crate) const fn hover_mut(&mut self) -> &mut Local<Hover> {
        &mut self.hover
    }

    /// The size its plot was last placed at, to write: kept only by a
    /// chart that shares the app's hover cell.
    pub(crate) const fn plot_size_mut(&mut self) -> &mut Local<[f32; 2]> {
        &mut self.plot_size
    }

    /// The stamp of its plot as it is now, of chart `st`'s state, for a
    /// chart that shares the app's hover cell: what a hover its pointer
    /// made is held against, by its own readout and the others'.
    pub(crate) fn plot_stamp(&self, rd: &Rd<'_, lane::Paint>, st: StateId<Self>) -> Stamp {
        let [cats, stacks] = *rd.memo(&self.shape);
        Stamp {
            writer: Some(st),
            size: *rd.local(&self.plot_size),
            cats,
            stacks,
        }
    }

    /// The memo of whether a hover is held now (in the app's cell, or the
    /// chart's own): it changes only as the pointer comes and goes, so the
    /// readout's Measure, which reads it first, runs at neither a sweep nor
    /// a locale switch with no hover.
    pub(crate) const fn hover_held(&self) -> &Memo<bool> {
        &self.held
    }

    /// The memo of the hover the readout draws ([`Hover::shown`]): a move
    /// from one segment of a bar to the next changes nothing here.
    pub(crate) const fn hover_shown(&self) -> &Memo<Hover> {
        &self.shown
    }
}

/// The stacks chart `st` hides, read in `rd`'s lane from the app's cell
/// when it has one ([`BarChart::hidden`]), else from its own.
pub(crate) fn hidden_of<'f, S: State, L: Lane>(
    rd: &Rd<'f, L>,
    st: StateId<ChartState>,
) -> &'f Hidden {
    let state = rd.state(st);
    match rd.local(&state.app_hidden) {
        Some(erased) => {
            let lens = erased
                .0
                .downcast_ref::<Lens<S, Local<Hidden>>>()
                .expect("a chart reads the hidden cell it was made with");
            rd.local(rd.field(*lens))
        }
        None => rd.local(&state.hidden),
    }
}

/// The stacks a legend hides, for one stack list: bit `k` hides stack `k`,
/// for the first [`MAX_ENTRIES`] stacks.
///
/// Over another list (a name, their order, or how many there are, among
/// the first [`MAX_ENTRIES`]) every stack shows: the bits name positions,
/// which mean nothing there. Data that returns to the list a stack was
/// hidden over hides the same stacks again; a press over another list
/// starts afresh. A chart keeps its own; an app that wants them to outlive
/// the chart hands it a cell ([`BarChart::hidden`]).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Hidden {
    mask: u16,
    /// The stamp of the list the mask was set over ([`list_of`]).
    list: u64,
}

impl Hidden {
    /// None hidden.
    pub const NONE: Self = Self { mask: 0, list: 0 };

    /// The stacks hidden over `stacks`, bit `k` for stack `k`: none once
    /// the list has changed.
    #[must_use]
    pub fn over(self, stacks: &[CatLabel]) -> u16 {
        if self.mask == 0 || self.list != list_of(stacks) {
            0
        } else {
            self.mask
        }
    }
}

/// The stamp of a stack list: its first [`MAX_ENTRIES`] labels, the ones a
/// legend can hide.
pub(crate) fn list_of(stacks: &[CatLabel]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    stacks[..stacks.len().min(MAX_ENTRIES)].hash(&mut h);
    h.finish()
}

/// Hides stack `k` of the list stamped `list` in `cell`, or shows it
/// again. Over a list other than the mask's, it starts afresh.
fn flip_hidden(cell: &mut Local<Hidden>, marks: &mut Marks, (k, list): (u8, u64)) {
    if usize::from(k) < MAX_ENTRIES {
        cell.edit_if(marks, |h| {
            let mask = if h.list == list { h.mask } else { 0 };
            *h = Hidden {
                mask: mask ^ (1 << k),
                list,
            };
            ((), true)
        });
    }
}

/// A legend entry's action: hide stack `k` of the list stamped `list`, or
/// show it again, in the chart's own cell or the app's.
pub(crate) struct Flip<S> {
    st: StateId<ChartState>,
    app: Option<Lens<S, Local<Hidden>>>,
    k: u8,
    list: u64,
}

impl<S> Flip<S> {
    pub(crate) const fn new(
        st: StateId<ChartState>,
        app: Option<Lens<S, Local<Hidden>>>,
        k: u8,
        list: u64,
    ) -> Self {
        Self { st, app, k, list }
    }
}

impl<S> Clone for Flip<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Flip<S> {}

impl<S> PartialEq for Flip<S> {
    fn eq(&self, other: &Self) -> bool {
        self.st == other.st && self.app == other.app && self.k == other.k && self.list == other.list
    }
}

impl<S: State> OnToggle for Flip<S> {
    fn toggle(&self, lease: &mut Lease<'_>) {
        let at = (self.k, self.list);
        match self.app {
            Some(lens) => {
                let _ = lease.update(lens.state(), move |s: &mut S, marks: &mut Marks| {
                    flip_hidden(lens.get_mut(s), marks, at);
                });
            }
            None => {
                let _ = lease.update(self.st, move |s: &mut ChartState, marks: &mut Marks| {
                    flip_hidden(&mut s.hidden, marks, at);
                });
            }
        }
    }
}

/// `lens`, read through its erased form.
fn read<'f, S: State>(rd: &Rd<'f, lane::Memo>, erased: &'f ErasedLens) -> &'f Cats {
    let lens = erased
        .0
        .downcast_ref::<Lens<S, Local<Cats>>>()
        .expect("a chart's memos read the lenses it was made with");
    rd.local(rd.field(*lens))
}

/// The chart's data, read through its erased lens.
fn data_of<'f, S: State>(rd: &Rd<'f, lane::Memo>, st: StateId<ChartState>) -> &'f Cats {
    read::<S>(rd, rd.local(&rd.state(st).data))
}

/// `v` at `scale` decimals, exactly (`scale` at least `v`'s).
fn widen(v: Fixed, scale: u8) -> i128 {
    i128::from(v.raw)
        .saturating_mul(10_i128.saturating_pow(u32::from(scale.saturating_sub(v.scale))))
}

/// The extent that holds both `a` and `b`, exactly: each end at the larger
/// scale, or at its own where it has no room at that one (a whole 100
/// against a target of 18 decimals). [`nice`] takes ends of two scales.
fn join(a: (Fixed, Fixed), b: (Fixed, Fixed)) -> (Fixed, Fixed) {
    let s = a.0.scale.max(a.1.scale).max(b.0.scale).max(b.1.scale);
    let held = |v: Fixed| i64::try_from(widen(v, s)).map_or(v, |raw| Fixed::new(raw, s));
    let lo = if widen(b.0, s) < widen(a.0, s) {
        b.0
    } else {
        a.0
    };
    let hi = if widen(b.1, s) > widen(a.1, s) {
        b.1
    } else {
        a.1
    };
    (held(lo), held(hi))
}

/// The extent of the targets a chart over `cats` categories draws: the
/// first stack's, for the categories the data has. `None` when it draws
/// none.
fn target_extent(target: &Cats, cats: usize) -> Option<(Fixed, Fixed)> {
    (0..target.cats().len().min(cats))
        .filter_map(|cat| target.value(cat, 0))
        .map(|v| (v, v))
        .reduce(join)
}

/// The tick sets of the shown data's extent (stacked sums when
/// `STACKED`), the drawn targets' taken in.
fn ticks_of<S: State, const STACKED: bool>(
    rd: &Rd<'_, lane::Memo>,
    st: StateId<ChartState>,
) -> TickSet {
    let state = rd.state(st);
    let data = data_of::<S>(rd, st);
    let hidden = hidden_of::<S, _>(rd, st).over(data.stacks());
    let mut extent = data.extent_shown(STACKED, hidden);
    if let Some(target) = rd.local(&state.target) {
        let target = read::<S>(rd, target);
        if let Some(drawn) = target_extent(target, data.cats().len()) {
            extent = join(extent, drawn);
        }
    }
    let (lo, hi) = extent;
    TickSet(std::array::from_fn(|i| {
        nice(lo, hi, MIN_TARGET + i as u8, true)
    }))
}

/// How many categories and stacks chart `st`'s data has.
fn shape_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> [u32; 2] {
    counts(data_of::<S>(rd, st))
}

/// Chart `st`'s hover, from the app's cell when it has one
/// ([`BarChart::hover`]), else from its own.
fn hover_in<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> Hover {
    let state = rd.state(st);
    match rd.local(&state.app_hover) {
        Some(erased) => {
            let lens = erased
                .0
                .downcast_ref::<Lens<S, Local<Hover>>>()
                .expect("a chart reads the hover cell it was made with");
            *rd.local(rd.field(*lens))
        }
        None => *rd.local(state.hover_cell()),
    }
}

/// Whether chart `st` holds a hover now.
fn held_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> bool {
    hover_in::<S>(rd, st).at.is_some()
}

/// The hover chart `st`'s readout draws ([`Hover::shown`]).
fn shown_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> Hover {
    hover_in::<S>(rd, st).shown()
}

/// The hovered category's label when [`cats_of`] does not hold it. It
/// reads the hover only past [`MAX_X_LABELS`] categories, where some go
/// unheld, and changes only when that label does: the readout's Measure
/// measures it in the frame that shows it.
fn unheld_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> Option<CatLabel> {
    let cats = data_of::<S>(rd, st).cats();
    if cats.len() <= MAX_X_LABELS {
        return None;
    }
    let cat = hover_in::<S>(rd, st).at?.index as usize;
    let least = cats.len().div_ceil(MAX_X_LABELS);
    if cat.is_multiple_of(least) {
        return None;
    }
    cats.get(cat).copied()
}

/// The category labels the axis can show.
fn cats_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> CatAxis {
    let cats = data_of::<S>(rd, st).cats();
    let mut axis = CatAxis {
        count: u32::try_from(cats.len()).unwrap_or(u32::MAX),
        held: [CatLabel::Text(InlineText::new()); MAX_X_LABELS],
    };
    let least = axis.least();
    for (to, from) in axis.held.iter_mut().zip(cats.iter().step_by(least)) {
        *to = *from;
    }
    axis
}

/// The stacks' labels, for the legend.
fn stacks_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> StackNames {
    let stacks = data_of::<S>(rd, st).stacks();
    let mut labels = [CatLabel::Text(InlineText::new()); MAX_ENTRIES];
    for (to, from) in labels.iter_mut().zip(stacks) {
        *to = *from;
    }
    StackNames {
        count: stacks.len().min(MAX_ENTRIES) as u8,
        labels,
    }
}

/// The bars and categories the plot may draw: the data's capacity, or its
/// size past it.
fn cap_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> Cap {
    let data = data_of::<S>(rd, st);
    let (cats, stacks) = data.capacity();
    let cats = cats.max(data.cats().len());
    let held = cats * stacks.max(data.stacks().len());
    Cap {
        bars: u32::try_from(held).unwrap_or(u32::MAX),
        cats: u32::try_from(cats).unwrap_or(u32::MAX),
    }
}

/// The space between the value labels and the plot, in points.
pub(crate) const Y_GAP: f32 = 6.0;

/// The value axis's width is a whole number of these, in points: it moves
/// only when the labels' width crosses one.
pub(crate) const Y_QUANTUM: f32 = 8.0;

/// The space between the plot and the category labels, in points.
pub(crate) const X_GAP: f32 = 4.0;

/// The size a chart takes where its constraints leave it free, in points.
pub const DEFAULT_SIZE: Size = Size::new(480.0, 240.0);

/// The chart's frame: owns its state and lays out its axes, plot, legend
/// and readout.
struct Frame<S, P> {
    chart: BarChart<S, P>,
}

impl<S, P: PartialEq> PartialEq for Frame<S, P> {
    fn eq(&self, other: &Self) -> bool {
        self.chart == other.chart
    }
}

impl<S: State, P: OnPick> Widget for Frame<S, P> {
    type Body = FrameBody<S, P>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::CHART).init()
    }

    fn make() -> FrameBody<S, P> {
        FrameBody {
            st: None,
            layout: StdCell::new(Layout::default()),
            _data: PhantomData,
        }
    }
}

/// Where the frame put its parts, from its Measure for its Place: the
/// value axis, the plot, the category axis, the legend if any and the
/// readout if any, in that order.
#[derive(Clone, Copy, Default, Debug)]
struct Layout {
    at: [[f32; 2]; 5],
}

/// The frame's body.
struct FrameBody<S, P> {
    st: Option<StateId<ChartState>>,
    layout: StdCell<Layout>,
    _data: PhantomData<fn(&S, &P)>,
}

/// The half label above and below the plot, for the end ticks' labels:
/// half the figures' line, rounded up to a whole point.
pub(crate) fn pad(cx: &mut MeasureCx<'_>, figures: StyleId) -> f32 {
    (cx.numeric(Num::int(0), figures).size.height / 2.0).ceil()
}

impl<S: State, P: OnPick> FrameBody<S, P> {
    /// Measures the legend `legend` (if any) in a chart `size` big, whose
    /// width it takes: the height it takes, with its gap.
    fn measure_legend(
        cx: &mut MeasureCx<'_>,
        legend: Option<kui_core::node::NodeId>,
        size: Size,
    ) -> f32 {
        let Some(legend) = legend else {
            return 0.0;
        };
        let took = cx.measure(
            legend,
            Constraints {
                min: Size::new(0.0, 0.0),
                max: Size::new(size.width, size.height),
            },
        );
        (took.height + LEGEND_GAP).min(size.height)
    }
}

impl<S: State, P: OnPick> Body for FrameBody<S, P> {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        let Some(frame) = cx.props::<Themed<Frame<S, P>>>() else {
            return;
        };
        let chart = frame.chart;
        self.st = cx.state(|s| ChartState::new(s, &chart));
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(st) = self.st else {
            return;
        };
        let frame = rd.widget::<Frame<S, P>>();
        let chart = frame.chart;
        let cap = *rd.memo(&rd.state(st).cap);
        let mut ui = Ui::new(cx.kids(), rd, frame.look);
        ui.add(AxisY {
            st,
            stack: chart.stack,
            unit: chart.axis.unit,
            figures: chart.figures,
            horizontal: chart.horizontal,
        });
        ui.add(Plot {
            data: chart.data,
            target: chart.target,
            st,
            stack: chart.stack,
            horizontal: chart.horizontal,
            over_under: chart.over_under,
            cap,
            hover: chart.hover,
            pick: chart.pick,
            pointer: chart.readout || P::RUNS || chart.hover.is_some(),
        });
        ui.add(AxisX {
            st,
            text: chart.text,
            horizontal: chart.horizontal,
        });
        if let Some(legend) = chart.legend {
            ui.add(LegendBar {
                st,
                app_hidden: chart.hidden,
                text: chart.text,
                legend,
                over_under: chart.over_under && chart.target.is_some(),
            });
        }
        if chart.readout {
            ui.add(Readout {
                data: chart.data,
                st,
                over_under: chart.target.filter(|_| chart.over_under),
                stack: chart.stack,
                unit: chart.axis.unit,
                horizontal: chart.horizontal,
                figures: chart.figures,
                text: chart.text,
                shared: chart.hover.is_some(),
            });
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let chart = rd.widget::<Frame<S, P>>().chart;
        let c = cx.constraints();
        let free = |max: f32, min: f32, default: f32| {
            if max.is_finite() {
                max
            } else {
                default.max(min)
            }
        };
        let size = c.constrain(Size::new(
            free(c.max.width, c.min.width, DEFAULT_SIZE.width),
            free(c.max.height, c.min.height, DEFAULT_SIZE.height),
        ));
        let Some(values) = cx.first_child() else {
            return size;
        };
        let Some(plot) = cx.next_sibling(values) else {
            return size;
        };
        let Some(cats) = cx.next_sibling(plot) else {
            return size;
        };
        let mut next = cx.next_sibling(cats);
        let legend = if chart.legend.is_some() { next } else { None };
        if legend.is_some() {
            next = legend.and_then(|l| cx.next_sibling(l));
        }
        let readout = if chart.readout { next } else { None };
        let height = size.height - Self::measure_legend(cx, legend, size);
        let legend_at = [0.0, height + LEGEND_GAP];
        let at = if chart.horizontal {
            // The categories down the left, the values under the plot.
            let values_h = (cx.numeric(Num::int(0), chart.figures).size.height + X_GAP).ceil();
            let plot_h = (height - values_h).max(0.0);
            // As the value axis on a vertical chart: constraints that do not
            // follow the chart's width, the width clamped here.
            let cats_w = cx
                .measure(
                    cats,
                    Constraints {
                        min: Size::new(0.0, plot_h),
                        max: Size::new(f32::INFINITY, plot_h),
                    },
                )
                .width
                .min(size.width / 3.0);
            let plot_w = (size.width - cats_w).max(0.0);
            let _ = cx.measure(plot, Constraints::tight(Size::new(plot_w, plot_h)));
            let _ = cx.measure(values, Constraints::tight(Size::new(plot_w, values_h)));
            (
                [[cats_w, plot_h], [cats_w, 0.0], [0.0, 0.0]],
                Size::new(plot_w, plot_h),
            )
        } else {
            let pad = pad(cx, chart.figures);
            let x_h = (cx.text("0", chart.text).size.height + X_GAP).ceil();
            let plot_h = (height - pad - x_h.max(pad)).max(0.0);
            let axis_h = pad + plot_h + pad;
            // The value axis takes its labels' width under constraints that
            // do not follow the chart's width, so a width-only resize keeps
            // its layout and runs it not at all; the frame gives it at most
            // half the chart (past that its labels run under the plot).
            let axis_w = cx
                .measure(
                    values,
                    Constraints {
                        min: Size::new(0.0, axis_h),
                        max: Size::new(f32::INFINITY, axis_h),
                    },
                )
                .width
                .min(size.width / 2.0);
            let plot_w = (size.width - axis_w).max(0.0);
            let _ = cx.measure(plot, Constraints::tight(Size::new(plot_w, plot_h)));
            let _ = cx.measure(cats, Constraints::tight(Size::new(plot_w, x_h)));
            (
                [[0.0, 0.0], [axis_w, pad], [axis_w, pad + plot_h]],
                Size::new(plot_w, plot_h),
            )
        };
        let (three, plot_size) = at;
        let mut at = [[0.0; 2]; 5];
        at[..3].copy_from_slice(&three);
        let mut n = 3;
        if legend.is_some() {
            at[n] = legend_at;
            n += 1;
        }
        // The readout lies over the plot, as big.
        if let Some(readout) = readout {
            let _ = cx.measure(readout, Constraints::tight(plot_size));
            at[n] = three[1];
        }
        self.layout.set(Layout { at });
        size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let Layout { at } = self.layout.get();
        let mut next = cx.first_child();
        let mut at = at.into_iter();
        while let (Some(child), Some([x, y])) = (next, at.next()) {
            cx.place(child, x, y);
            next = cx.next_sibling(child);
        }
    }
}

/// Two charts' states, in a window with no root.
#[cfg(test)]
pub(crate) fn two_states() -> [StateId<ChartState>; 2] {
    kui_core::state! {
        struct Data {
            cats: Local<Cats>,
        }
    }
    let mut phases = kui_core::phase::Phases::unrooted(Default::default(), || {}, |_| {});
    let mut lease = phases.lease();
    let data = lease.insert_state(|cx| Data {
        cats: cx.local(Cats::with_capacity(1, 1)),
    });
    let chart = BarChart::new(Data::cats(data));
    [(); 2].map(|()| lease.insert_state(|cx| ChartState::new(cx, &chart)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The joined extent holds both, exactly, at the larger scale.
    #[test]
    fn a_target_s_extent_joins_the_data_s_at_the_larger_scale() {
        let data = (Fixed::new(-150, 2), Fixed::new(12_345, 2));
        let target = (Fixed::new(3, 0), Fixed::new(200, 0));
        assert_eq!(
            join(data, target),
            (Fixed::new(-150, 2), Fixed::new(20_000, 2))
        );
        let target = (Fixed::new(-5, 0), Fixed::new(1, 1));
        assert_eq!(
            join(data, target),
            (Fixed::new(-500, 2), Fixed::new(12_345, 2))
        );
    }

    /// Ends with no room at the larger scale stay as they are, and the
    /// ticks still cover them: whole amounts of 100 against a target of 18
    /// decimals, either way round.
    #[test]
    fn an_extent_of_far_apart_scales_is_not_cut() {
        let data = (Fixed::new(-100, 0), Fixed::new(100, 0));
        let target = (Fixed::new(5, 18), Fixed::new(1_500_000_000_000_000_000, 18));
        for (lo, hi) in [join(data, target), join(target, data)] {
            assert_eq!((lo, hi), data);
            let ticks = nice(lo, hi, 6, true);
            let ends = (ticks.tick(0), ticks.tick(ticks.count - 1));
            assert_eq!(widen(ends.0, 18), -100 * 10_i128.pow(18), "{ends:?}");
            assert_eq!(widen(ends.1, 18), 100 * 10_i128.pow(18), "{ends:?}");
        }
    }

    /// A horizontal axis asks for half the intervals of a vertical one as
    /// long.
    #[test]
    fn a_horizontal_axis_asks_for_half_the_intervals() {
        let set = TickSet(std::array::from_fn(|i| {
            nice(
                Fixed::new(0, 0),
                Fixed::new(1_000, 0),
                MIN_TARGET + i as u8,
                true,
            )
        }));
        // 240 points up and 480 across both ask for 5 intervals.
        let up = set.for_axis(240.0, false);
        let across = set.for_axis(480.0, true);
        assert_eq!(up, across);
        // At one length, across takes fewer ticks: 6 against 11.
        let up = set.for_axis(480.0, false);
        assert!(across.count < up.count, "{} {}", across.count, up.count);
    }
}
