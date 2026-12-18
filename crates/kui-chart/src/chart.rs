//! [`BarChart`]: categories × stacks of exact amounts as bars, over a value
//! axis and a category axis.
//!
//! **Nodes.** The chart is a component that names one frame, keyed by its
//! data's cell, so a chart rebound to another cell mounts afresh. The
//! frame owns the chart's state ([`ChartState`], made at its mount) and
//! lays out three nodes: the value axis on the left, the plot, and the
//! category axis under it.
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
    Body, BuildCx, InitCx, Lens, MeasureCx, Memo, PlaceCx, Rd, State, StateCx, StateId, lane,
};
use kui_text::StyleId;
use kui_widgets::{Component, InlineText, Themed, Ui, Widget, WidgetProps};

use crate::axis::{AxisX, AxisY, MAX_X_LABELS};
use crate::kinds;
use crate::labels::Unit;
use crate::locale::Currency;
use crate::plot::Plot;
use crate::ticks::{MAX_TARGET, MIN_TARGET, NiceTicks, nice};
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
/// The data is read through a lens on a `Local<Cats>`: a write that keeps
/// the ticks repaints the plot alone. Every prop is compared, so a chart
/// named again with equal props runs nothing.
///
/// A chart named over another cell mounts afresh: a mount's work and a few
/// allocations, once. A chart that follows a selection rebinds once per
/// change; to change what it shows every frame, write the shown data into
/// one cell instead ([`Cats::set_from`] within its capacity allocates
/// nothing and repaints the plot alone).
///
/// **Text styles** ([`Self::styles`]): the figures' style should be a
/// single-line numeric one (`.single_line().numeric()`), and the names'
/// single line with `TextOverflow::Visible`: so neither is cut to a width,
/// and a live resize shapes no text. The default is style 0 for both.
pub struct BarChart<S> {
    data: Lens<S, Local<Cats>>,
    stack: Stack,
    axis: ValueAxis,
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
            && self.stack == other.stack
            && self.axis == other.axis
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
            stack: Stack::Stacked,
            axis: ValueAxis::number(),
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

    /// The styles of the value labels (`figures`) and of the category
    /// labels (`text`); see the type's doc.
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
        // by the data's cell, a chart named over another cell mounts anew.
        let key = cell_key(ui.field(self.data).src(), self.data.state().erased());
        ui.keyed(key, |ui| {
            ui.add(Frame { chart: *self });
        });
    }
}

/// The frame's key for the data cell `src` in state `state`.
fn cell_key(src: u32, state: kui_core::phase::ErasedStateId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    src.hash(&mut h);
    state.hash(&mut h);
    h.finish()
}

/// The data's lens, erased to the state type its memos cannot name.
pub(crate) struct DataLens(Box<dyn Any + Send>);

/// The ticks of every count an axis can ask for, from [`MIN_TARGET`] to
/// [`MAX_TARGET`] intervals: an axis's length picks one, so a resize
/// reads the memo and computes nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TickSet([NiceTicks; TARGETS]);

/// How many tick counts a [`TickSet`] holds.
const TARGETS: usize = (MAX_TARGET - MIN_TARGET + 1) as usize;

impl TickSet {
    /// The ticks for an axis `length` long ([`crate::ticks::target_for`]).
    pub(crate) fn for_length(&self, length: f32) -> &NiceTicks {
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

kui_core::state! {
    /// What a chart owns: its data's lens, and the memos its axes read.
    pub(crate) struct ChartState {
        data: Local<DataLens>,
        ticks: [Memo<TickSet>; 2],
        cats: Memo<CatAxis>,
        cap: Memo<u32>,
    }
}

impl ChartState {
    /// The state of a chart over `data`.
    fn new<S: State>(cx: &mut StateCx<'_, Self>, data: Lens<S, Local<Cats>>) -> Self {
        Self {
            data: cx.local(DataLens(Box::new(data))),
            ticks: [cx.memo(ticks_of::<S, false>), cx.memo(ticks_of::<S, true>)],
            cats: cx.memo(cats_of::<S>),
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
}

/// The chart's data, read through its erased lens.
fn data_of<'f, S: State>(rd: &Rd<'f, lane::Memo>, st: StateId<ChartState>) -> &'f Cats {
    let erased = rd.local(&rd.state(st).data);
    let lens = erased
        .0
        .downcast_ref::<Lens<S, Local<Cats>>>()
        .expect("a chart's memos read the lens it was made with");
    rd.local(rd.field(*lens))
}

/// The tick sets of the data's extent: stacked sums when `STACKED`.
fn ticks_of<S: State, const STACKED: bool>(
    rd: &Rd<'_, lane::Memo>,
    st: StateId<ChartState>,
) -> TickSet {
    let (lo, hi) = data_of::<S>(rd, st).extent(STACKED);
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

/// The bars the plot may draw: the data's capacity, or its size past it.
fn cap_of<S: State>(rd: &Rd<'_, lane::Memo>, st: StateId<ChartState>) -> u32 {
    let data = data_of::<S>(rd, st);
    let (cats, stacks) = data.capacity();
    let held = cats.max(data.cats().len()) * stacks.max(data.stacks().len());
    u32::try_from(held).unwrap_or(u32::MAX)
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

/// The chart's frame: owns its state and lays out its axes and plot.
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
            layout: StdCell::new(Layout::default()),
            _data: PhantomData,
        }
    }
}

/// Where the frame put its parts, from its Measure for its Place.
#[derive(Clone, Copy, Default, Debug)]
struct Layout {
    /// The value axis's width.
    axis_w: f32,
    /// The space above the plot (half a label, so the top label shows).
    pad: f32,
    /// The plot's height.
    plot_h: f32,
}

/// The frame's body.
struct FrameBody<S> {
    st: Option<StateId<ChartState>>,
    layout: StdCell<Layout>,
    _data: PhantomData<fn(&S)>,
}

/// The half label above and below the plot, for the end ticks' labels:
/// half the figures' line, rounded up to a whole point.
pub(crate) fn pad(cx: &mut MeasureCx<'_>, figures: StyleId) -> f32 {
    (cx.numeric(Num::int(0), figures).size.height / 2.0).ceil()
}

impl<S: State> Body for FrameBody<S> {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        let Some(frame) = cx.props::<Themed<Frame<S>>>() else {
            return;
        };
        let data = frame.chart.data;
        self.st = cx.state(|s| ChartState::new(s, data));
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
        });
        ui.add(Plot {
            data: chart.data,
            st,
            stack: chart.stack,
            cap,
        });
        ui.add(AxisX {
            st,
            text: chart.text,
        });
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
        let pad = pad(cx, chart.figures);
        let x_h = (cx.text("0", chart.text).size.height + X_GAP).ceil();
        let plot_h = (size.height - pad - x_h.max(pad)).max(0.0);
        let Some(axis_y) = cx.first_child() else {
            return size;
        };
        let axis_h = pad + plot_h + pad;
        // The value axis takes its labels' width under constraints that do
        // not follow the chart's width, so a width-only resize keeps its
        // layout and runs it not at all; the frame gives it at most half
        // the chart (past that its labels run under the plot).
        let axis_w = cx
            .measure(
                axis_y,
                Constraints {
                    min: Size::new(0.0, axis_h),
                    max: Size::new(f32::INFINITY, axis_h),
                },
            )
            .width
            .min(size.width / 2.0);
        let plot_w = (size.width - axis_w).max(0.0);
        let plot = cx.next_sibling(axis_y);
        if let Some(plot) = plot {
            let _ = cx.measure(plot, Constraints::tight(Size::new(plot_w, plot_h)));
            if let Some(axis_x) = cx.next_sibling(plot) {
                let _ = cx.measure(axis_x, Constraints::tight(Size::new(plot_w, x_h)));
            }
        }
        self.layout.set(Layout {
            axis_w,
            pad,
            plot_h,
        });
        size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let Layout {
            axis_w,
            pad,
            plot_h,
        } = self.layout.get();
        let mut next = cx.first_child();
        let mut at = [[0.0, 0.0], [axis_w, pad], [axis_w, pad + plot_h]].into_iter();
        while let (Some(child), Some([x, y])) = (next, at.next()) {
            cx.place(child, x, y);
            next = cx.next_sibling(child);
        }
    }
}
