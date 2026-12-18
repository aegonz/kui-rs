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

use std::any::Any;
use std::cell::Cell as StdCell;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::layout::{Constraints, Size};
use kui_core::node::MountSpec;
use kui_core::numeric::Num;
use kui_core::phase::{
    Action, Body, BuildCx, InitCx, Lens, Marks, MeasureCx, Memo, PlaceCx, Rd, State, StateCx,
    StateId, lane,
};
use kui_locale::Fixed;
use kui_text::StyleId;
use kui_widgets::{Component, InlineText, Label, Text, Themed, Toggle, Ui, Widget, WidgetProps};

use crate::axis::{AxisX, AxisY, MAX_X_LABELS};
use crate::data::shown;
use crate::kinds;
use crate::labels::Unit;
use crate::legend::{ENTRY_GAP, LEGEND_GAP, Legend, MAX_ENTRIES, Names, SWATCH_GAP, Swatch};
use crate::locale::Currency;
use crate::plot::{Cap, Plot};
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
pub struct BarChart<S> {
    data: Lens<S, Local<Cats>>,
    target: Option<Lens<S, Local<Cats>>>,
    stack: Stack,
    axis: ValueAxis,
    horizontal: bool,
    over_under: bool,
    legend: Option<Legend>,
    figures: StyleId,
    text: StyleId,
}

impl<S> Clone for BarChart<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for BarChart<S> {}

impl<S> PartialEq for BarChart<S> {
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
    }
}

impl<S: State> BarChart<S> {
    /// A stacked bar chart of `data`, its values plain numbers.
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
        }
    }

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
    /// [`MAX_ENTRIES`] of them.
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
}

impl<S: State> Component for BarChart<S> {
    fn view(&self, ui: &mut Ui<'_>) {
        // The frame owns the state its memos read the data through: keyed
        // by the data's cell and the target's, a chart named over another
        // cell mounts anew.
        let state = self.data.state().erased();
        let data = ui.field(self.data).src();
        let target = self.target.map(|t| (ui.field(t).src(), t.state().erased()));
        let key = cell_key(data, state, target);
        ui.keyed(key, |ui| {
            ui.add(Frame { chart: *self });
        });
    }
}

/// The frame's key for the data cell `src` in state `state` and the
/// target's cell, if any.
fn cell_key(
    src: u32,
    state: kui_core::phase::ErasedStateId,
    target: Option<(u32, kui_core::phase::ErasedStateId)>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    src.hash(&mut h);
    state.hash(&mut h);
    target.hash(&mut h);
    h.finish()
}

/// A lens, erased to the state type its memos cannot name.
pub(crate) struct DataLens(Box<dyn Any + Send>);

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
    /// legend hides, and the memos its axes and legend read.
    pub(crate) struct ChartState {
        data: Local<DataLens>,
        target: Local<Option<DataLens>>,
        hidden: Local<Hidden>,
        ticks: [Memo<TickSet>; 2],
        cats: Memo<CatAxis>,
        stacks: Memo<StackNames>,
        cap: Memo<Cap>,
    }
}

impl ChartState {
    /// The state of a chart over `data`, its target `target`.
    fn new<S: State>(
        cx: &mut StateCx<'_, Self>,
        data: Lens<S, Local<Cats>>,
        target: Option<Lens<S, Local<Cats>>>,
    ) -> Self {
        Self {
            data: cx.local(DataLens(Box::new(data))),
            target: cx.local(target.map(|t| DataLens(Box::new(t)))),
            hidden: cx.local(Hidden::default()),
            ticks: [cx.memo(ticks_of::<S, false>), cx.memo(ticks_of::<S, true>)],
            cats: cx.memo(cats_of::<S>),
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

    /// The stacks the legend hides.
    pub(crate) const fn hidden_cell(&self) -> &Local<Hidden> {
        &self.hidden
    }
}

/// The stacks a legend hides, for one stack list: bit `k` hides stack
/// `k`. Over another list (a name, their order, or how many there are,
/// among the first [`MAX_ENTRIES`]) every stack shows: the bits name
/// positions, which mean nothing there. Data that returns to the stamped
/// list hides the same stacks again; a press over another list starts
/// afresh.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct Hidden {
    mask: u16,
    /// The stamp of the list the mask was set over ([`list_of`]).
    list: u64,
}

impl Hidden {
    /// The stacks hidden over `stacks`: none once the list has changed.
    /// Stamps the list only while a stack is hidden.
    pub(crate) fn over(self, stacks: &[CatLabel]) -> u16 {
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

/// Hides stack `k` of the list stamped `list`, or shows it again: a legend
/// entry's action. Over a list other than the mask's, it starts afresh.
fn flip_hidden(st: &mut ChartState, marks: &mut Marks, (k, list): (u8, u64)) {
    if usize::from(k) < MAX_ENTRIES {
        st.hidden.edit_if(marks, |h| {
            let mask = if h.list == list { h.mask } else { 0 };
            *h = Hidden {
                mask: mask ^ (1 << k),
                list,
            };
            ((), true)
        });
    }
}

/// `lens`, read through its erased form.
fn read<'f, S: State>(rd: &Rd<'f, lane::Memo>, erased: &'f DataLens) -> &'f Cats {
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

/// The extent that holds both `a` and `b`, at the larger scale.
fn join(a: (Fixed, Fixed), b: (Fixed, Fixed)) -> (Fixed, Fixed) {
    let s = a.0.scale.max(a.1.scale).max(b.0.scale).max(b.1.scale);
    let lo = widen(a.0, s).min(widen(b.0, s));
    let hi = widen(a.1, s).max(widen(b.1, s));
    let held = |v: i128| i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX });
    (Fixed::new(held(lo), s), Fixed::new(held(hi), s))
}

/// The tick sets of the shown data's extent (stacked sums when
/// `STACKED`), the targets' taken in.
fn ticks_of<S: State, const STACKED: bool>(
    rd: &Rd<'_, lane::Memo>,
    st: StateId<ChartState>,
) -> TickSet {
    let state = rd.state(st);
    let data = data_of::<S>(rd, st);
    let hidden = rd.local(&state.hidden).over(data.stacks());
    let mut extent = data.extent_shown(STACKED, hidden);
    if let Some(target) = rd.local(&state.target) {
        let target = read::<S>(rd, target);
        if !target.is_empty() {
            extent = join(extent, target.extent(false));
        }
    }
    let (lo, hi) = extent;
    TickSet(std::array::from_fn(|i| {
        nice(lo, hi, MIN_TARGET + i as u8, true)
    }))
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

/// The chart's frame: owns its state and lays out its axes, plot and
/// legend.
struct Frame<S> {
    chart: BarChart<S>,
}

impl<S> PartialEq for Frame<S> {
    fn eq(&self, other: &Self) -> bool {
        self.chart == other.chart
    }
}

impl<S: State> Widget for Frame<S> {
    type Body = FrameBody<S>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::CHART).init()
    }

    fn make() -> FrameBody<S> {
        FrameBody {
            st: None,
            names: Names::default(),
            layout: StdCell::new(Layout::default()),
            _data: PhantomData,
        }
    }
}

/// Where the frame put its parts, from its Measure for its Place: the
/// value axis, the plot, the category axis and the legend, in that order.
#[derive(Clone, Copy, Default, Debug)]
struct Layout {
    at: [[f32; 2]; 4],
}

/// The frame's body.
struct FrameBody<S> {
    st: Option<StateId<ChartState>>,
    /// The legend's names.
    names: Names,
    layout: StdCell<Layout>,
    _data: PhantomData<fn(&S)>,
}

/// The half label above and below the plot, for the end ticks' labels:
/// half the figures' line, rounded up to a whole point.
pub(crate) fn pad(cx: &mut MeasureCx<'_>, figures: StyleId) -> f32 {
    (cx.numeric(Num::int(0), figures).size.height / 2.0).ceil()
}

impl<S: State> FrameBody<S> {
    /// The legend's row of entries, one a stack.
    fn legend(
        &mut self,
        ui: &mut Ui<'_>,
        rd: &Rd<'_, lane::Build>,
        chart: &BarChart<S>,
        legend: Legend,
    ) {
        let Some(st) = self.st else {
            return;
        };
        let state = rd.state(st);
        let names = *rd.memo(&state.stacks);
        let list = list_of(names.labels());
        let hidden = rd.local(&state.hidden).over(names.labels());
        let loc = rd.locale();
        let over_under = chart.over_under && chart.target.is_some();
        let text = chart.text;
        let names_held = &mut self.names;
        ui.row().gap(ENTRY_GAP).center().show(|ui| {
            for (k, label) in names.labels().iter().enumerate() {
                let name = Text::shared(names_held.name(k, label, loc));
                let on = shown(k, hidden);
                let swatch = Swatch {
                    stack: k as u8,
                    over_under,
                    hidden: !on,
                };
                ui.keyed(k as u64, |ui| {
                    ui.row().gap(SWATCH_GAP).center().show(|ui| {
                        ui.add(swatch);
                        if legend.is_toggles() {
                            let flip = Action::with(st, (k as u8, list), flip_hidden);
                            ui.add(Toggle::labeled(on, name, text, flip));
                        } else {
                            ui.add(Label::text(name, text));
                        }
                    });
                });
            }
        });
    }

    /// Measures the legend `legend` (if any) in a chart `size` big: the
    /// height it takes with its gap, and its width.
    fn measure_legend(
        cx: &mut MeasureCx<'_>,
        legend: Option<kui_core::node::NodeId>,
        size: Size,
    ) -> (f32, f32) {
        let Some(legend) = legend else {
            return (0.0, 0.0);
        };
        let took = cx.measure(
            legend,
            Constraints {
                min: Size::new(0.0, 0.0),
                max: Size::new(size.width, size.height),
            },
        );
        ((took.height + LEGEND_GAP).min(size.height), took.width)
    }
}

impl<S: State> Body for FrameBody<S> {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        let Some(frame) = cx.props::<Themed<Frame<S>>>() else {
            return;
        };
        let (data, target) = (frame.chart.data, frame.chart.target);
        self.st = cx.state(|s| ChartState::new(s, data, target));
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(st) = self.st else {
            return;
        };
        let frame = rd.widget::<Frame<S>>();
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
        });
        ui.add(AxisX {
            st,
            text: chart.text,
            horizontal: chart.horizontal,
        });
        if let Some(legend) = chart.legend {
            self.legend(&mut ui, rd, &chart, legend);
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let chart = rd.widget::<Frame<S>>().chart;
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
        let legend = cx.next_sibling(cats);
        let (band, legend_w) = Self::measure_legend(cx, legend, size);
        let height = size.height - band;
        let legend_at = [
            ((size.width - legend_w) / 2.0).max(0.0),
            height + LEGEND_GAP,
        ];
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
            [[cats_w, plot_h], [cats_w, 0.0], [0.0, 0.0], legend_at]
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
            [[0.0, 0.0], [axis_w, pad], [axis_w, pad + plot_h], legend_at]
        };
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
