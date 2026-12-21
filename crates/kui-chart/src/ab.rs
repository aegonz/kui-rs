//! The chart's frames: the timing check's `chart/` rows (kui-render-bench's
//! `ab`) and the tests' mounts, one definition for both. Not API.
//!
//! - [`TicksMoney`] (`chart/ticks_money_12`): a value axis's ticks and
//!   their money labels, cut into parts, in en-US, de-DE and fr-FR, with no
//!   window. Each step moves the data's top by a little, so the ticks and
//!   labels are computed afresh.
//! - [`ChartLoad`] mounts up to four bar charts of a [`Board`] under the
//!   caller's theme and fonts, in en-US, and waits for the figures'
//!   numeric table. Its steps, each asserting what its frame ran, so a
//!   frame that did less stops the run instead of reading as faster:
//!   - [`ChartLoad::data_step`] (`chart/bars_96_data`,
//!     `chart/bars_1000_data`): one amount of the first chart changes by
//!     [`STEP`] ($500) and back, inside the same ticks. Only the plot
//!     repaints: no Build, Measure, Place or Props, one segment, the
//!     background and every bar.
//!   - [`ChartLoad::resize_step`] (`chart/resize_drag`): the window widens
//!     by 4 points a frame, 400 points and back, as a live drag does. The
//!     charts lay out and their plots, category axes and readouts repaint
//!     (a readout with no pointer draws nothing); their value axes, whose
//!     height does not change, run not at all.
//!   - [`ChartLoad::scheme_step`] (`chart/scheme_switch`): the scheme
//!     flips one way and back. No node runs and no record is written: the
//!     palette's slots change.
//!   - [`ChartLoad::locale_step`] (`chart/locale_switch`): the locale
//!     flips between en-US and de-DE. Each axis of each chart repaints.
//!   - [`ChartLoad::hover_step`] (`chart/hover_bars`,
//!     `chart/hover_days_365`): the pointer moves to the next category of
//!     the first chart, across them all and back. The readout alone
//!     repaints: one segment, in the overlay band. Over a year of days
//!     ([`year_of_days`]), a day whose label the category axis does not
//!     hold runs the readout's Measure too, which measures that label.
//!   - [`ChartLoad::still_step`] (`chart/hover_still`): the pointer moves a
//!     point inside one bar and back. No cell is written and no node runs.
//!   - [`ChartLoad::away_step`] (`chart/readout_hidden`): the pointer moves
//!     over the charts' value axes, never a plot. No node runs, and the
//!     readouts hold nothing in the band ([`ChartLoad::band_records`]).
//!   - [`ChartLoad::idle_step`] (`chart/idle`): after the pointer has left,
//!     the window wants no frame for the next 2 s.
//!
//! The caller brings the theme and the fonts, so the chart reaches no
//! theme crate and no test font of its own (kui-core's dependency gate).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Button, Input, Modifiers, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::ParentData;
use kui_core::node::{NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, Lens, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, StateId,
    TextConfig,
};
use kui_core::visits::Visits;
use kui_locale::testing::fixture;
use kui_locale::{CivilDate, Currency, Fixed, Locale};
use kui_records::{DeltaCapacity, FrameDelta, KindId};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::Scheme;
use kui_widgets::{Component, SchemeId, ScrollState, Theme, Themes, ToggleBody, Ui};

use crate::axis::{AxisXBody, MAX_X_LABELS};
use crate::chart::Flip;
use crate::kinds;
use crate::labels::{self, Split, Unit};
use crate::readout::ReadoutBody;
use crate::ticks::{MAX_TARGET, nice};
use crate::{BarChart, CatLabel, Cats, Hidden, Hover, Legend, Month, Pick, Stack, ValueAxis};

/// The locale `id`, from kui-locale's captured fixtures.
#[must_use]
pub fn locale(id: &str) -> Locale {
    Locale::from_raw(&fixture(id).raw).0
}

/// A value axis's ticks and labels with no window (`chart/ticks_money_12`).
pub struct TicksMoney {
    locales: [Locale; 3],
    step: i64,
}

impl Default for TicksMoney {
    fn default() -> Self {
        Self::new()
    }
}

impl TicksMoney {
    /// The three locales, made once.
    #[must_use]
    pub fn new() -> Self {
        Self {
            locales: [locale("en_US"), locale("de_DE"), locale("fr_FR")],
            step: 0,
        }
    }

    /// One step: the ticks of 0 to about $10,000 for 12 intervals, and each
    /// tick's label in each locale, cut into parts. Returns the parts
    /// written (a label a tick, at least 6 a locale: the step after one
    /// that would pass 12 intervals is at most 2.5 times as long).
    ///
    /// # Panics
    ///
    /// When a locale wrote fewer than 6 labels.
    #[inline]
    pub fn step(&mut self) -> usize {
        self.step = (self.step + 1) % 1_000;
        let hi = Fixed::new(1_000_000 + self.step * 997, 2);
        let ticks = nice(Fixed::new(0, 2), hi, MAX_TARGET, true);
        let unit = Unit::Money(Currency::code(*b"USD"));
        let mut parts = 0;
        for loc in &self.locales {
            let mut written = 0;
            for tick in ticks.iter() {
                let split = Split::of(&labels::value(tick, &ticks, unit, loc));
                parts += split.len();
                written += 1;
            }
            assert!(written >= 6, "a label a tick: {written}");
        }
        parts
    }
}

kui_core::state! {
    /// The charts' data, one cell a chart.
    pub struct Board {
        /// The first chart's.
        pub c0: Local<Cats>,
        /// The second chart's.
        pub c1: Local<Cats>,
        /// The third chart's.
        pub c2: Local<Cats>,
        /// The fourth chart's.
        pub c3: Local<Cats>,
        /// Which cell the first chart shows (0 to 3): a chart named over
        /// another cell.
        pub pick: Local<u8>,
        /// The last bar a click picked, with [`Shape::pick`].
        pub picked: Local<Option<Pick>>,
        /// The hover the charts share, with [`Shape::shared`].
        pub hover: Local<Hover>,
        /// The stacks the charts hide, with [`Shape::shared`].
        pub hidden: Local<Hidden>,
    }
}

/// The action a click on a bar runs, with [`Shape::pick`]: it keeps the
/// pick.
fn picked(cx: &mut ActionCx<'_>, board: StateId<Board>, (): (), pick: Pick) {
    let _ = cx.update(board, move |b: &mut Board, marks: &mut Marks| {
        b.picked.set(marks, Some(pick))
    });
}

/// The most charts a [`ChartLoad`] mounts.
pub const CHARTS: usize = 4;

impl Board {
    /// The lens on chart `i`'s data.
    #[must_use]
    pub fn lens(id: StateId<Self>, i: usize) -> Lens<Self, Local<Cats>> {
        match i {
            0 => Self::c0(id),
            1 => Self::c1(id),
            2 => Self::c2(id),
            _ => Self::c3(id),
        }
    }

    /// Chart `i`'s data cell.
    pub const fn cell(&mut self, i: usize) -> &mut Local<Cats> {
        match i {
            0 => &mut self.c0,
            1 => &mut self.c1,
            2 => &mut self.c2,
            _ => &mut self.c3,
        }
    }
}

/// Category `cat`'s amount in stack `stack`, in cents: positive, rising
/// with both, so the first category's stack is the lowest.
#[must_use]
pub const fn amount(cat: usize, stack: usize) -> i64 {
    10_000 + 3_700 * cat as i64 + 1_100 * stack as i64
}

/// A board's data: `cats` months from January 2026 by `stacks` groups,
/// each amount [`amount`]'s, in cents.
#[must_use]
pub fn board_cats(cats: usize, stacks: usize) -> Cats {
    let names: Vec<CatLabel> = (0..cats)
        .map(|c| {
            let month = Month::new(2026 + (c / 12) as i32, (c % 12) as u8 + 1)
                .expect("a month from January 2026");
            CatLabel::Month(month)
        })
        .collect();
    let groups: Vec<CatLabel> = (0..stacks)
        .map(|s| CatLabel::text(&format!("Group {}", s + 1)))
        .collect();
    let minor: Vec<i64> = (0..cats)
        .flat_map(|c| (0..stacks).map(move |s| amount(c, s)))
        .collect();
    let mut data = Cats::with_capacity(cats, stacks);
    data.set_from(&names, &groups, &minor, 2);
    data
}

/// A year of days from 1 July 2025, one bar a day in one stack, in cents:
/// the category axis holds one day's label in every 16.
#[must_use]
pub fn year_of_days() -> Cats {
    let from = CivilDate::new(2025, 7, 1).expect("a date").days();
    let days: Vec<CatLabel> = (0..365)
        .map(|i| CatLabel::Day(CivilDate::from_days(from + i).expect("a date")))
        .collect();
    let minor: Vec<i64> = (0..365).map(|i| 70_000 + 3_000 * (i % 11)).collect();
    let mut data = Cats::with_capacity(365, 1);
    data.set_from(&days, &[CatLabel::text("Spent")], &minor, 2);
    data
}

/// What a [`ChartLoad`] mounts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shape {
    /// How many charts, one under another (at most [`CHARTS`]).
    pub charts: usize,
    /// Each chart's categories.
    pub cats: usize,
    /// Each chart's stacks.
    pub stacks: usize,
    /// Stacked or grouped.
    pub stack: Stack,
    /// The value axis.
    pub axis: ValueAxis,
    /// The window's size, in points.
    pub size: (u32, u32),
    /// Device pixels a point ([`Self::at`]).
    pub scale: f32,
    /// The board cell each chart takes its targets from, if any.
    pub target: Option<u8>,
    /// Over and under in their own colours.
    pub over_under: bool,
    /// Bars that grow rightward.
    pub horizontal: bool,
    /// A legend under each chart.
    pub legend: Option<Legend>,
    /// A click on a bar keeps the pick in the board ([`Board::picked`]).
    pub pick: bool,
    /// The charts share the board's hover and hidden stacks.
    pub shared: bool,
    /// The charts stand in a vertical scroll.
    pub scroll: bool,
    /// One chart, mounted straight under the window, so it takes the
    /// window's size: a short or tall plot. Else the charts stand in a
    /// column, where a lone chart takes its default height; the `chart/`
    /// workloads keep that tree.
    pub fill: bool,
    /// The charts' column gives way in a row, which asks it, and so each
    /// chart, its size in dry runs before it lays it out.
    pub asked: bool,
    /// The screen's view reads the board's hover, as an app's may.
    pub reads_hover: bool,
}

impl Shape {
    /// One chart of `cats` months by `stacks` groups, stacked, in dollars,
    /// in a 640 by 240 window at 1x.
    #[must_use]
    pub const fn bars(cats: usize, stacks: usize) -> Self {
        Self {
            charts: 1,
            cats,
            stacks,
            stack: Stack::Stacked,
            axis: ValueAxis::money(Currency::code(*b"USD")),
            size: (640, 240),
            scale: 1.0,
            target: None,
            over_under: false,
            horizontal: false,
            legend: None,
            pick: false,
            shared: false,
            scroll: false,
            fill: false,
            asked: false,
            reads_hover: false,
        }
    }

    /// The same charts on a display of `scale` device pixels a point.
    #[must_use]
    pub const fn at(self, scale: f32) -> Self {
        Self { scale, ..self }
    }

    /// `charts` charts of 12 months by 8 groups, one under another.
    #[must_use]
    pub const fn board(charts: usize) -> Self {
        Self {
            charts,
            size: (640, 240 * charts as u32),
            ..Self::bars(12, 8)
        }
    }
}

/// Runs `check` at 1x and at 2x: text is laid out on whole device pixels,
/// and digits on their own pitch at 1x alone, so a layout that holds at one
/// scale may not at the other.
pub fn each_scale(check: fn(f32)) {
    for scale in [1.0, 2.0] {
        eprintln!("at {scale}x");
        check(scale);
    }
}

/// `size` points as device pixels at `scale`.
fn device(size: (u32, u32), scale: f32) -> [u32; 2] {
    [size.0, size.1].map(|v| (v as f32 * scale).round() as u32)
}

/// The charts, one under another (in a scroll with [`Shape::scroll`]);
/// the first over the cell the board's `pick` names.
#[derive(PartialEq)]
struct Screen {
    board: StateId<Board>,
    shape: Shape,
    figures: StyleId,
    text: StyleId,
    scroll: StateId<ScrollState>,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        if self.shape.reads_hover {
            let _ = ui.read(&ui.state(self.board).hover);
        }
        if self.shape.scroll {
            ui.scroll(self.scroll).show(|ui| self.charts(ui));
        } else {
            self.charts(ui);
        }
    }
}

impl Screen {
    /// Chart `i`, over cell `cell`.
    fn add_chart(&self, ui: &mut Ui<'_>, i: usize, cell: usize) {
        let shape = self.shape;
        let mut chart = BarChart::new(Board::lens(self.board, cell))
            .stack(shape.stack)
            .value_axis(shape.axis)
            .over_under(shape.over_under)
            .styles(self.figures, self.text);
        if let Some(target) = shape.target {
            chart = chart.target(Board::lens(self.board, usize::from(target)));
        }
        if shape.horizontal {
            chart = chart.horizontal();
        }
        if let Some(legend) = shape.legend {
            chart = chart.legend(legend);
        }
        if shape.shared {
            chart = chart
                .hover(Board::hover(self.board))
                .hidden(Board::hidden(self.board));
        }
        ui.keyed(i as u64, |ui| {
            if shape.pick {
                ui.add(chart.on_pick(Action::new(self.board, (), picked)));
            } else {
                ui.add(chart);
            }
        });
    }

    /// The charts, in a column, or the one chart alone with
    /// [`Shape::fill`].
    fn charts(&self, ui: &mut Ui<'_>) {
        let pick = usize::from(*ui.read(&ui.state(self.board).pick));
        if self.shape.fill {
            self.add_chart(ui, 0, pick);
            return;
        }
        let charts = |ui: &mut Ui<'_>| {
            for i in 0..self.shape.charts {
                let cell = if i == 0 { pick } else { i };
                self.add_chart(ui, i, cell);
            }
        };
        if self.shape.asked {
            ui.row().show(|ui| {
                ui.column().data(ParentData::shrink(1)).show(charts);
            });
        } else {
            ui.column().show(charts);
        }
    }
}

/// The styles a chart's mount declares: figures and names.
#[must_use]
pub fn declare(declared: &mut DeclaredStyles) -> (StyleId, StyleId) {
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let figures = declared.declare(&base.single_line().numeric());
    let text = declared.declare(&base.single_line().overflow(TextOverflow::Visible));
    (figures, text)
}

/// Bar charts mounted and settled (see the module doc).
pub struct ChartLoad {
    phases: Phases,
    delta: FrameDelta,
    themes: Themes,
    board: StateId<Board>,
    shape: Shape,
    /// The other scheme, when one was added.
    scheme: Option<SchemeId>,
    locales: [Arc<Locale>; 2],
    /// How many steps each kind has taken.
    steps: u64,
    /// The window's width now, and the way it is moving.
    width: u32,
    widening: bool,
    /// The nodes above the charts' frames, which a resize lays out again.
    above: u64,
    /// The input a click hands the window, kept so a warm click allocates
    /// nothing.
    pending: Pending,
    /// The first chart's plot, in the window: `[x, y, width, height]`.
    plot: [f32; 4],
    /// The first chart's value axis, in the window.
    values: [f32; 4],
    /// The first chart's plot node and value axis node.
    placed: [Option<NodeId>; 2],
    /// Whether the next frame reads `plot` and `values` again: after a
    /// click or a pick, which may change the value axis's width.
    relaid: bool,
    /// The scroll's state ([`Shape::scroll`]).
    scroll: StateId<ScrollState>,
}

/// What [`ChartLoad::data_step`] adds to the first amount and takes away
/// again, in cents: $500.
///
/// Enough to move the first category's bars by a pixel on 125 categories,
/// never enough to change the ticks: a Paint whose records equal the stored
/// ones writes no segment, so a step that moved no bar would measure
/// nothing.
pub const STEP: i64 = 50_000;

/// How far [`ChartLoad::resize_step`] widens the window, and by how much a
/// frame, in points.
pub const DRAG: (u32, u32) = (400, 4);

impl ChartLoad {
    /// Mount `shape`'s charts under `theme` with `fonts`, in en-US, with
    /// `other` added as a second scheme when given; run the first frame
    /// and wait (up to 10 s) for the figures' numeric table to land, so no
    /// step measures that wait.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land within 10 s, or `shape` asks for
    /// more than [`CHARTS`] charts, or fills the window with other than one.
    #[must_use]
    pub fn new(
        theme: &Theme,
        fonts: Arc<FontLibrary>,
        shape: Shape,
        other: Option<Scheme>,
    ) -> Self {
        let data = board_cats(shape.cats, shape.stacks);
        Self::with_data(theme, fonts, shape, other, &data)
    }

    /// [`Self::new`] with each chart over `data` (`shape`'s categories and
    /// stacks are then only what the steps assert).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    #[must_use]
    pub fn with_data(
        theme: &Theme,
        fonts: Arc<FontLibrary>,
        shape: Shape,
        other: Option<Scheme>,
        data: &Cats,
    ) -> Self {
        assert!(shape.charts <= CHARTS, "at most {CHARTS} charts");
        assert!(
            !shape.fill || (shape.charts == 1 && !shape.scroll),
            "a shape that fills the window holds one chart, with no scroll"
        );
        let mut declared = DeclaredStyles::new();
        let (figures, text) = declare(&mut declared);
        let config = Config {
            nodes: 256,
            rows: 64,
            text: Some(TextConfig::new(fonts, declared)),
            ..Config::default()
        };
        let locales = [Arc::new(locale("en_US")), Arc::new(locale("de_DE"))];
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        let [w, h] = device(shape.size, shape.scale);
        unrooted.set_viewport(w, h, shape.scale);
        let (themes, scheme, board, scroll) = {
            let mut lease = unrooted.lease();
            let themes = theme.install_with(&mut lease, &[&crate::CATALOG]);
            let scheme = other.map(|s| themes.add_scheme(&mut lease, s));
            let _ = lease.pin_locale(Some(Arc::clone(&locales[0])));
            let board = lease.insert_state(|cx| Board {
                c0: cx.local(data.clone()),
                c1: cx.local(data.clone()),
                c2: cx.local(data.clone()),
                c3: cx.local(data.clone()),
                pick: cx.local(0),
                picked: cx.local(None),
                hover: cx.local(Hover::NONE),
                hidden: cx.local(Hidden::NONE),
            });
            let scroll = lease.insert_state(ScrollState::new);
            (themes, scheme, board, scroll)
        };
        let phases = unrooted.root(themes.root(Screen {
            board,
            shape,
            figures,
            text,
            scroll,
        }));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            themes,
            board,
            shape,
            scheme,
            locales,
            steps: 0,
            width: shape.size.0,
            widening: true,
            above: 0,
            pending: Pending::new(),
            plot: [0.0; 4],
            values: [0.0; 4],
            placed: [None; 2],
            relaid: false,
            scroll,
        };
        load.phases.frame(true, &mut load.delta);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let landed = {
                let engine = load.phases.text_mut().expect("text engine installed");
                engine.drain_numeric();
                engine.numeric(figures).is_some()
            };
            if landed {
                break;
            }
            assert!(Instant::now() < deadline, "the numeric table did not land");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Settle the waiter's repaint once the numeric table has landed.
        load.delta.reset();
        load.phases.frame(false, &mut load.delta);
        load.delta.reset();
        load.above = load.above_frames();
        load.placed = [
            load.nodes_of(kinds::PLOT).first().copied(),
            load.nodes_of(kinds::AXIS_Y).first().copied(),
        ];
        load.place();
        load
    }

    /// Reads the first chart's plot and value axis where the last frame
    /// put them.
    fn place(&mut self) {
        let [plot, values] = (self.placed).map(|id| {
            id.and_then(|id| self.phases.abs_rect(id))
                .unwrap_or_default()
        });
        self.plot = plot;
        self.values = values;
    }

    /// The records chart `chart`'s readout holds, in the overlay band.
    ///
    /// # Panics
    ///
    /// If there is no chart `chart`, or it has no readout.
    #[must_use]
    pub fn band_records(&self, chart: usize) -> usize {
        let id = self.nodes_of(kinds::READOUT)[chart];
        self.phases
            .stored_segment(id)
            .map_or(0, |segment| segment.records.len())
    }

    /// The card chart `chart`'s readout drew last, `[x0, y0, x1, y1]` in
    /// its plot, and the plot's size; no card while it draws none.
    ///
    /// # Panics
    ///
    /// If there is no chart `chart`, or it has no readout.
    #[must_use]
    pub fn card(&self, chart: usize) -> (Option<[f32; 4]>, [f32; 2]) {
        let id = self.nodes_of(kinds::READOUT)[chart];
        let body = (self.phases)
            .body::<ReadoutBody<Board>>(id)
            .expect("a readout");
        let rect = self.phases.abs_rect(id).unwrap_or_default();
        (body.card, [rect[2], rect[3]])
    }

    /// Whether chart `chart`'s readout has measured its card.
    ///
    /// # Panics
    ///
    /// If there is no chart `chart`, or it has no readout.
    #[must_use]
    pub fn readout_measured(&self, chart: usize) -> bool {
        self.readout_measures(chart) > 0
    }

    /// How many times chart `chart`'s readout has measured text: its card,
    /// or a category label the axis does not hold.
    ///
    /// # Panics
    ///
    /// If there is no chart `chart`, or it has no readout.
    #[must_use]
    pub fn readout_measures(&self, chart: usize) -> u32 {
        let id = self.nodes_of(kinds::READOUT)[chart];
        (self.phases)
            .body::<ReadoutBody<Board>>(id)
            .map_or(0, ReadoutBody::measures)
    }

    /// Where the first chart's category `cat` is, in the window: its
    /// slot's middle, two points from the plot's bottom (its left on a
    /// horizontal chart), over its first stack's bar.
    #[must_use]
    pub fn over(&self, cat: usize) -> [f32; 2] {
        let [x, y, w, h] = self.plot;
        let cats = self.shape.cats.max(1) as f32;
        let mid = cat as f32 + 0.5;
        if self.shape.horizontal {
            [x + 2.0, y + mid * h / cats]
        } else {
            [x + mid * w / cats, y + h - 2.0]
        }
    }

    /// A point off every plot, in the window: the middle of the first
    /// chart's value axis, moved down by `chart` charts' share of the
    /// window's height (each chart's value axis on a board of charts).
    #[must_use]
    pub fn off(&self, chart: usize) -> [f32; 2] {
        let [x, y, w, h] = self.values;
        let tall = self.shape.size.1 as f32 / self.shape.charts.max(1) as f32;
        [x + w / 2.0, y + h / 2.0 + chart as f32 * tall]
    }

    /// The first chart's plot, in the window: `[x, y, width, height]`,
    /// where the mount, or the frame after the last click or pick, put it
    /// (a hidden stack can narrow the value axis). No step reads it again
    /// after a data write, as no step's write changes the ticks.
    #[must_use]
    pub const fn plot(&self) -> [f32; 4] {
        self.plot
    }

    /// The hover the charts share ([`Shape::shared`]).
    pub fn shared_hover(&mut self) -> Hover {
        let lease = self.phases.lease();
        lease
            .state(self.board)
            .map_or(Hover::NONE, |b| *b.hover.get(&lease))
    }

    /// Hands the window `input`, dispatched; no frame.
    pub fn input(&mut self, input: Input) {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, Instant::now());
    }

    /// The pointer moves to `at` (window points), dispatched; no frame.
    pub fn move_to(&mut self, at: [f32; 2]) {
        let stamp = Stamp::at(Instant::now());
        self.input(Input::Move {
            at: Point::new(at[0], at[1]),
            stamp,
        });
    }

    /// The pointer leaves the window, dispatched; no frame.
    pub fn leave(&mut self) {
        let stamp = Stamp::at(Instant::now());
        self.input(Input::Leave { stamp });
    }

    /// A wheel click down where the pointer is, dispatched; no frame.
    pub fn wheel(&mut self) {
        let stamp = Stamp::at(Instant::now());
        self.input(Input::Wheel {
            delta: Point::new(0.0, -10.0),
            phase: WheelPhase::None,
            stamp,
        });
    }

    /// Each mounted node of `kind`, in slot order (mount order, on a
    /// window that freed no node).
    fn nodes_of(&self, kind: NodeKind) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut found = Vec::new();
        let (mut seen, mut index) = (0, 0_u32);
        while seen < nodes.len() {
            if let Some(node) = nodes.node_at(index) {
                seen += 1;
                if node.kind() == kind {
                    found.push(node.id());
                }
            }
            index += 1;
        }
        found
    }

    /// How many nodes stand above the charts' frames.
    fn above_frames(&self) -> u64 {
        let nodes = self.phases.nodes();
        let mut above: Vec<NodeId> = Vec::new();
        for frame in self.nodes_of(kinds::CHART) {
            let mut at = nodes.node(frame).and_then(|n| n.parent());
            while let Some(id) = at {
                if !above.contains(&id) {
                    above.push(id);
                }
                at = nodes.node(id).and_then(|n| n.parent());
            }
        }
        above.len() as u64
    }

    /// Chart `chart`'s category axis: its length (its width, or its height
    /// down a horizontal chart's left), and where each shown label starts
    /// along it and how long it is along it, in order, in points.
    ///
    /// # Panics
    ///
    /// If there is no chart `chart`.
    #[must_use]
    pub fn x_labels(&self, chart: usize) -> (f32, Vec<[f32; 2]>) {
        let id = self.nodes_of(kinds::AXIS_X)[chart];
        let length = self
            .phases
            .abs_rect(id)
            .map_or(0.0, |r| if self.shape.horizontal { r[3] } else { r[2] });
        let body = self.phases.body::<AxisXBody>(id).expect("a category axis");
        let placed = body.placed();
        (
            length,
            placed.shown().iter().map(|l| [l.at, l.along]).collect(),
        )
    }

    /// How many times chart `chart`'s category axis widened its centred
    /// stride, in its last Measure, for its labels to clear.
    ///
    /// # Panics
    ///
    /// If there is no chart `chart`.
    #[must_use]
    pub fn x_widened(&self, chart: usize) -> u8 {
        let id = self.nodes_of(kinds::AXIS_X)[chart];
        let body = self.phases.body::<AxisXBody>(id).expect("a category axis");
        body.placed().widened
    }

    /// Gives the window `width` by `height` points, at its scale; no
    /// frame.
    pub fn resize(&mut self, width: u32, height: u32) {
        let [w, h] = device((width, height), self.shape.scale);
        self.phases.set_viewport(w, h, self.shape.scale);
    }

    /// The window.
    #[must_use]
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The window, to drive by hand.
    pub const fn phases_mut(&mut self) -> &mut Phases {
        &mut self.phases
    }

    /// The last frame's records.
    #[must_use]
    pub const fn delta(&self) -> &FrameDelta {
        &self.delta
    }

    /// The window's themes.
    #[must_use]
    pub const fn themes(&self) -> Themes {
        self.themes
    }

    /// The locales it switches between: en-US, then de-DE.
    #[must_use]
    pub const fn locales(&self) -> &[Arc<Locale>; 2] {
        &self.locales
    }

    /// The board's state.
    #[must_use]
    pub const fn board(&self) -> StateId<Board> {
        self.board
    }

    /// The last bar a click picked ([`Shape::pick`]).
    #[must_use]
    pub fn picked(&mut self) -> Option<Pick> {
        let lease = self.phases.lease();
        lease.state(self.board).and_then(|b| *b.picked.get(&lease))
    }

    /// How far the scroll ([`Shape::scroll`]) has moved its content down,
    /// in points.
    pub fn scrolled(&mut self) -> f32 {
        let lease = self.phases.lease();
        lease
            .state(self.scroll)
            .map_or(0.0, |s| s.offset().get(&lease)[1])
    }

    /// What it mounted.
    #[must_use]
    pub const fn shape(&self) -> Shape {
        self.shape
    }

    /// Write chart `i`'s data with `write` (which returns whether it
    /// changed anything, as `Local::edit_if` asks).
    pub fn write(&mut self, i: usize, write: impl FnOnce(&mut Cats) -> bool + Send + 'static) {
        let mut lease = self.phases.lease();
        lease.update(self.board, move |b: &mut Board, marks: &mut Marks| {
            b.cell(i).edit_if(marks, |c| ((), write(c)));
        });
    }

    /// Show cell `cell` (0 to 3) in the first chart.
    pub fn pick(&mut self, cell: u8) {
        let mut lease = self.phases.lease();
        lease.update(self.board, move |b: &mut Board, marks: &mut Marks| {
            let _ = b.pick.set(marks, cell);
        });
        self.relaid = true;
    }

    /// The centres of the legends' toggles, in the window, in mount order:
    /// a chart's entries in stack order, the charts in order.
    #[must_use]
    pub fn toggles(&self) -> Vec<[f32; 2]> {
        (self.toggle_rects().into_iter())
            .map(|[x, y, w, h]| [x + w / 2.0, y + h / 2.0])
            .collect()
    }

    /// The legends' toggles, `[x, y, width, height]` in the window, in
    /// [`Self::toggles`]' order.
    #[must_use]
    pub fn toggle_rects(&self) -> Vec<[f32; 4]> {
        let nodes = self.phases.nodes();
        // Slot order, which is mount order on a window that freed no node.
        let mut found: Vec<NodeId> = Vec::new();
        let (mut seen, mut index) = (0, 0_u32);
        while seen < nodes.len() {
            if let Some(node) = nodes.node_at(index) {
                seen += 1;
                let id = node.id();
                let toggle = self.phases.body::<ToggleBody<Flip<Board>>>(id);
                if toggle.is_some() {
                    found.push(id);
                }
            }
            index += 1;
        }
        (found.iter())
            .filter_map(|&id| self.phases.abs_rect(id))
            .collect()
    }

    /// A press and a release of the primary button at `at` (window
    /// points), dispatched; no frame. No move comes before it.
    pub fn click(&mut self, at: [f32; 2]) {
        let point = Point::new(at[0], at[1]);
        for down in [true, false] {
            let stamp = Stamp::at(Instant::now());
            let (button, modifiers) = (Button::Primary, Modifiers::NONE);
            self.pending.push(if down {
                Input::Down {
                    button,
                    at: point,
                    modifiers,
                    stamp,
                }
            } else {
                Input::Up {
                    button,
                    at: point,
                    modifiers,
                    stamp,
                }
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.relaid = true;
    }

    /// Pin the locale `loc`.
    pub fn pin(&mut self, loc: Arc<Locale>) {
        let _ = self.phases.lease().pin_locale(Some(loc));
    }

    /// Run a frame into a fresh delta: what it visited.
    pub fn frame(&mut self) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        let visits = self.phases.visits().since(before);
        if std::mem::take(&mut self.relaid) {
            self.place();
        }
        visits
    }

    /// The records the last frame wrote of `kind`, every segment's.
    #[must_use]
    pub fn records(&self, kind: KindId) -> u32 {
        (self.delta.segments().iter())
            .flat_map(|write| self.delta.runs_of(write))
            .filter(|run| run.kind == kind)
            .map(|run| run.count)
            .sum()
    }

    /// One data step (see the module doc). Returns its Paint visits (1).
    ///
    /// # Panics
    ///
    /// If the frame ran other than the plot's Paint, or the plot drew
    /// other than its background and its bars (all but at most 1 % of
    /// them, those under a pixel).
    #[inline]
    pub fn data_step(&mut self) -> u64 {
        self.steps += 1;
        let v = amount(0, 0) + STEP * (self.steps & 1) as i64;
        self.write(0, move |c| c.set_one(0, 0, v));
        let visits = self.frame();
        assert_eq!(visits.lane(BUILD), 0, "a data step runs 0 Build");
        assert_eq!(visits.lane(MEASURE), 0, "a data step runs 0 Measure");
        assert_eq!(visits.lane(PLACE), 0, "a data step runs 0 Place");
        assert_eq!(visits.lane(PROPS), 0, "a data step runs 0 Props");
        assert_eq!(visits.lane(PAINT), 1, "a data step repaints the plot");
        assert_eq!(self.delta.segments().len(), 1, "the plot's segment alone");
        // A bar that snaps to no pixel draws nothing: on 125 categories
        // a few of the first ones' are under a pixel.
        let bars = (self.shape.cats * self.shape.stacks) as u32;
        let quads = self.records(KindId::Quad);
        assert!(
            (1 + bars - bars / 100..=1 + bars).contains(&quads),
            "the background and every bar a pixel tall: {quads} of {}",
            1 + bars
        );
        visits.lane(PAINT)
    }

    /// One resize step (see the module doc). Returns the frame's Paint
    /// visits.
    ///
    /// # Panics
    ///
    /// If the frame laid out other than the nodes above the charts and each
    /// chart's frame, plot, category axis and readout, or repainted other
    /// than each chart's plot, category axis and readout (which draws
    /// nothing with no pointer) and one node above the charts (which writes
    /// no segment): a value axis never runs. Or if the shape has a legend or
    /// horizontal bars: it times the plain chart.
    #[inline]
    pub fn resize_step(&mut self) -> u64 {
        assert!(
            self.shape.legend.is_none() && !self.shape.horizontal,
            "a resize step times plain vertical charts"
        );
        let (span, by) = DRAG;
        let base = self.shape.size.0;
        if self.widening && self.width + by > base + span {
            self.widening = false;
        } else if !self.widening && self.width < base + by {
            self.widening = true;
        }
        self.width = if self.widening {
            self.width + by
        } else {
            self.width - by
        };
        self.resize(self.width, self.shape.size.1);
        let visits = self.frame();
        let charts = self.shape.charts as u64;
        assert_eq!(
            visits.lane(MEASURE),
            self.above + 4 * charts,
            "a resize lays out the nodes above the charts and each chart's frame, plot, \
             category axis and readout, never a value axis"
        );
        assert_eq!(
            visits.lane(PAINT),
            3 * charts + 1,
            "a resize repaints each plot, category axis and readout and one node above the \
             charts, never a value axis"
        );
        assert!(self.records(KindId::Glyph) > 0, "the category labels");
        visits.lane(PAINT)
    }

    /// One scheme step (see the module doc). Returns the palette writes
    /// (1).
    ///
    /// # Panics
    ///
    /// If no second scheme was added, or the frame visited a node or wrote
    /// a record.
    #[inline]
    pub fn scheme_step(&mut self) -> u64 {
        self.steps += 1;
        let scheme = if self.steps & 1 == 1 {
            self.scheme.expect("a second scheme")
        } else {
            SchemeId::INSTALLED
        };
        let changed = self.themes.set_scheme(&mut self.phases.lease(), scheme);
        assert!(changed, "every step switches");
        let visits = self.frame();
        assert_eq!(
            visits.nodes_visited(),
            0,
            "a scheme switch runs no chart node"
        );
        assert_eq!(self.delta.segments().len(), 0, "and writes no record");
        let writes = self.delta.palette_writes().len() as u64;
        assert!(writes >= 1, "the palette's slots change");
        writes
    }

    /// One locale step (see the module doc). Returns the frame's Paint
    /// visits.
    ///
    /// # Panics
    ///
    /// If the frame repainted fewer than each chart's two axes.
    #[inline]
    pub fn locale_step(&mut self) -> u64 {
        self.steps += 1;
        let loc = Arc::clone(&self.locales[(self.steps & 1) as usize]);
        self.pin(loc);
        let visits = self.frame();
        let charts = self.shape.charts as u64;
        assert!(
            visits.lane(PAINT) >= 2 * charts,
            "a locale switch repaints each axis"
        );
        assert!(self.records(KindId::Glyph) > 0, "the labels");
        visits.lane(PAINT)
    }

    /// One hover step (see the module doc), after a first hover
    /// ([`Self::hover_on`]), which also measures the card. Returns its Paint
    /// visits (1).
    ///
    /// # Panics
    ///
    /// If the frame ran other than the readout's Paint, or it drew no text;
    /// past [`MAX_X_LABELS`] categories, the readout's Measure may run too,
    /// once (over a label the category axis does not hold).
    #[inline]
    pub fn hover_step(&mut self) -> u64 {
        self.steps += 1;
        let last = self.shape.cats.max(2) - 1;
        let i = (self.steps % (2 * last as u64)) as usize;
        let cat = if i <= last { i } else { 2 * last - i };
        self.move_to(self.over(cat));
        let visits = self.frame();
        assert_eq!(visits.lane(BUILD), 0, "a hover runs 0 Build");
        let measures = u64::from(self.shape.cats > MAX_X_LABELS);
        assert!(
            visits.lane(MEASURE) <= measures,
            "a hover runs 0 Measure, or the readout's past {MAX_X_LABELS} categories"
        );
        assert_eq!(visits.lane(PLACE), 0, "a hover runs 0 Place");
        assert_eq!(visits.lane(PROPS), 0, "a hover runs 0 Props");
        assert_eq!(visits.lane(PAINT), 1, "a hover repaints the readout alone");
        assert_eq!(self.delta.segments().len(), 1, "the readout's segment");
        assert!(self.records(KindId::Glyph) > 0, "the card's text");
        visits.lane(PAINT)
    }

    /// Puts the pointer over the first chart's category `cat` and runs the
    /// frame: what a [`Self::still_step`] starts from.
    pub fn hover_on(&mut self, cat: usize) -> Visits {
        self.move_to(self.over(cat));
        self.frame()
    }

    /// One still step (see the module doc), over the category
    /// [`Self::hover_on`] put the pointer on. Returns the nodes the frame
    /// visited (0).
    ///
    /// # Panics
    ///
    /// If the frame visited a node or wrote a record.
    #[inline]
    pub fn still_step(&mut self, cat: usize) -> u64 {
        self.steps += 1;
        let [x, y] = self.over(cat);
        self.move_to([x + (self.steps & 1) as f32, y]);
        let visits = self.frame();
        assert_eq!(
            visits.nodes_visited(),
            0,
            "a move inside one bar runs nothing"
        );
        assert_eq!(self.delta.segments().len(), 0, "and writes no record");
        visits.nodes_visited()
    }

    /// One step away from the plots (see the module doc). Returns the nodes
    /// the frame visited (0).
    ///
    /// # Panics
    ///
    /// If the frame visited a node or wrote a record.
    #[inline]
    pub fn away_step(&mut self) -> u64 {
        self.steps += 1;
        let charts = self.shape.charts.max(1) as u64;
        self.move_to(self.off((self.steps % charts) as usize));
        let visits = self.frame();
        assert_eq!(
            visits.nodes_visited(),
            0,
            "a pointer off the plots runs nothing"
        );
        assert_eq!(self.delta.segments().len(), 0, "and writes no record");
        visits.nodes_visited()
    }

    /// One idle step (see the module doc). Returns the frames the window
    /// wants (0).
    ///
    /// # Panics
    ///
    /// If the window wants a frame now or within 2 s, or has a paint wake.
    #[inline]
    pub fn idle_step(&mut self) -> u64 {
        let now = Instant::now();
        let wants = [now, now + Duration::from_secs(2)].map(|at| self.phases.wants_frame_at(at));
        assert_eq!(wants, [false, false], "an idle chart wants no frame");
        assert!(self.phases.next_paint_wake().is_none(), "and no paint wake");
        u64::from(wants[0]) + u64::from(wants[1])
    }
}
