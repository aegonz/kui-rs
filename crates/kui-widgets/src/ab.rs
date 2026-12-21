//! The frames of `kui-render-bench ab`'s `widgets/` workloads, and the
//! window its `render/feel_switch_1k` scene draws. Not API.
//!
//! The timing check builds base's copy of the tool's workloads against
//! head's crates (kui-core's `ab` module says why), so the workloads call
//! these loads: a PR that changes the theme, the key or the builder changes
//! the bodies here, and the check measures it as a product change.
//!
//! Each frame asserts what it did, the positive controls the rows rest on:
//! the nodes each lane visited, exactly; the segments written again (a
//! repaint whose records came out equal writes none, so a switch that drew
//! nothing new stops the run); the palette range published. A frame that
//! did less stops the run instead of reading as faster. The asserts are a
//! few compares a frame on both sides.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::feel::Corners;
use kui_core::anim::{Activity, Curve as FxCurve};
use kui_core::cells::Local;
use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Axis, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Action, BUILD, Body, Config, MEASURE, Marks, Memo, PAINT, PLACE, PROPS, PaintCx, Phases, Rd,
    SEMANTICS, StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphRec, KindId, PaletteEntry, PresentTime, RowWrite,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_types::icon::IconId;

use crate::catalog::{Catalog, PartId, PartSpec, Shape, room};
use crate::chassis::CH_PRESS;
use crate::feel::{
    CatalogLook, Curve, FINISHES, Feel, Finish, Kernel, Layer, MOTION_MS, Part, PartDraw, PartRow,
    Position, Press, Recipe, State, Sweep, Transition, paint_part,
};
use crate::fx::{Ambient, AmbientKind, Anchor, Blend, EffectSet, Emitter, Sprite, States};
use crate::look::{Theme, WidgetProps};
use crate::panels;
use crate::probe;
use crate::theme::{
    ACCENT_TOKENS, AccentBlock, CHROME_TOKENS, ChromeBlock, Colour, ColourSpec, Ref, Scheme, Srgb,
    Token,
};
use crate::themes::{FeelId, PaletteId, SchemeId, Themes};
use crate::{
    BusyBar, Button, ButtonBody, Component, Icon, IconSize, Lay, OwnCx, Root, ScrollAxes,
    ScrollState, Spinner, Ui, Widget,
};

pub use crate::field::ab::{FieldStep, FieldTypeLoad, HistoryStepLoad};

/// The chart catalog's colour shape, under the test id.
///
/// Eight series roots, their soft mixes at 24 % over the plot background,
/// over, under, target, forecast, and the plot background, declared last.
/// The colour rows and kui-widgets' tests register it; kui-chart declares
/// its own.
pub static CHART_SHAPE: Catalog =
    Catalog::new(CatalogId::TEST, "chart shape", &[], &[]).with_colours(&CHART_SHAPE_COLOURS);

/// [`CHART_SHAPE`]'s soft series' percent.
const CHART_SOFT: u8 = 24;

/// [`CHART_SHAPE`]'s colours.
static CHART_SHAPE_COLOURS: [ColourSpec; 21] = [
    ColourSpec::token("series.0", Token::Accent),
    ColourSpec::token("series.1", Token::Warning),
    ColourSpec::token("series.2", Token::ChartMean),
    ColourSpec::token("series.3", Token::AccentLo),
    ColourSpec::token("series.4", Token::Success),
    ColourSpec::token("series.5", Token::Danger),
    ColourSpec::token("series.6", Token::SuccessLo),
    ColourSpec::token("series.7", Token::DangerLo),
    ColourSpec::mixed("series_soft.0", Ref::Local(0), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.1", Ref::Local(1), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.2", Ref::Local(2), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.3", Ref::Local(3), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.4", Ref::Local(4), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.5", Ref::Local(5), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.6", Ref::Local(6), CHART_SOFT, Ref::Local(20)),
    ColourSpec::mixed("series_soft.7", Ref::Local(7), CHART_SOFT, Ref::Local(20)),
    ColourSpec::token("over", Token::Danger),
    ColourSpec::token("under", Token::Success),
    ColourSpec::token("target", Token::Warning),
    ColourSpec::token("forecast", Token::Muted),
    ColourSpec::token("plot_bg", Token::Bg),
];

/// The keys on a [`ThemeLoad`]'s board.
pub const KEYS: usize = 1_000;
/// Every this many keys, one is Primary: 100 of the 1,000.
const PRIMARY_EVERY: usize = 10;
/// The Primary keys.
pub const PRIMARY_KEYS: usize = KEYS / PRIMARY_EVERY;
/// Keys in a row of the board.
const ROW: usize = 40;
/// The board's viewport, in pixels at scale 1.
const VIEW: (u32, u32) = (2_048, 2_048);

/// Probe key with squarer corners: another recipe in the same layout.
static SWITCH_KEY: Recipe = Recipe {
    radius: Corners::all(6.0),
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
/// Probe Primary key with squarer corners.
static SWITCH_DOME: Recipe = Recipe {
    radius: Corners::all(6.0),
    ..*probe::FEEL.recipe(Part::KEY, Finish::Primary)
};
/// Probe focus ring with squarer corners.
static SWITCH_RING: Recipe = Recipe {
    radius: Corners::all(6.0),
    ..*probe::FEEL.recipe(Part::FOCUS_RING, Finish::Neutral)
};
/// Probe feel with another recipe in every part and finish, each in the same
/// layout: a switch to it repaints every key and measures none.
static SWITCH: Feel = probe::FEEL
    .derive("bench switch")
    .part(Part::KEY, &SWITCH_KEY)
    .with(Part::KEY, Finish::Primary, &SWITCH_DOME)
    .part(Part::FOCUS_RING, &SWITCH_RING);
/// Probe feel with its Primary key alone overridden.
static OVERRIDE: Feel =
    probe::FEEL
        .derive("bench override")
        .with(Part::KEY, Finish::Primary, &SWITCH_DOME);
/// Probe scheme with another background and pressed low: a switch to it
/// writes every token of both ambient blocks.
const NIGHT: Scheme = probe::SCHEME
    .derive("bench night")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::PressLo, Srgb::hex(0x10_12_18));

/// What a [`ThemeLoad`] frame switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeStep {
    /// `widgets/feel_switch_1k`: the window's feel, between the installed feel
    /// and one that differs in every part. Paint runs on every key.
    Feel,
    /// `widgets/feel_override_1k`: between the installed feel and one that
    /// differs in the Primary key alone. Paint runs on the 100 Primary keys.
    Override,
    /// `widgets/scheme_switch_1k`: the window's scheme. No lane runs; the
    /// palette publishes both ambient blocks (and the extension block, with
    /// catalog colours: `widgets/scheme_switch_ext_1k`).
    Scheme,
    /// `widgets/palette_switch_1k`: the window's palette, between the
    /// installed one and one with another accent. No lane runs; the palette
    /// publishes the ambient accent block (and the extension block when a
    /// catalog colour falls back to an accent token:
    /// `widgets/palette_switch_ext_1k`).
    Palette,
}

/// A board of [`KEYS`] keys in rows of 40 under the window's theme, one
/// in ten Primary, switched one way and back on alternate frames.
pub struct ThemeLoad {
    phases: Phases,
    delta: FrameDelta,
    themes: Themes,
    step: ThemeStep,
    feel: FeelId,
    scheme: SchemeId,
    palette: PaletteId,
    /// The extension entries a scheme switch writes after both ambient
    /// blocks, and a palette switch after the accent block.
    ext: (usize, usize),
    /// Whether the window holds the other feel, scheme or palette.
    flipped: bool,
    /// The watched entry the last palette frame published: the
    /// background's on a scheme switch, the accent's on a palette switch.
    bg: PaletteEntry,
    /// Node-owned resting chassis rows emitted by the first frame's `Props`
    /// pass, replayed alongside `Phases::replay` in [`Self::replay`].
    initial_rows: Vec<RowWrite>,
}

impl ThemeLoad {
    /// The board in a 2,048-pixel square at scale 1 using the neutral `probe`
    /// theme (for `kui-widgets`'s own tests; `kui-render-bench` passes a real
    /// theme via [`Self::with_theme`]), past its first frame.
    #[must_use]
    pub fn new(step: ThemeStep) -> Self {
        Self::with_viewport(step, VIEW.0, VIEW.1, 1.0)
    }

    /// The board in a `width` by `height` pixel viewport at `scale` using the
    /// neutral `probe` theme (for `kui-widgets`'s own tests), past its first
    /// frame.
    #[must_use]
    pub fn with_viewport(step: ThemeStep, width: u32, height: u32, scale: f32) -> Self {
        let other = if step == ThemeStep::Override {
            &OVERRIDE
        } else {
            &SWITCH
        };
        Self::with_theme(step, width, height, scale, probe::THEME, other, NIGHT)
    }

    /// The board driven by a caller-supplied `theme`, alternate `other_feel`,
    /// and alternate `other_scheme`.
    #[must_use]
    pub fn with_theme(
        step: ThemeStep,
        width: u32,
        height: u32,
        scale: f32,
        theme: Theme,
        other_feel: &'static Feel,
        other_scheme: Scheme,
    ) -> Self {
        Self::with_catalogs(
            step,
            width,
            height,
            scale,
            theme,
            other_feel,
            other_scheme,
            &[],
        )
    }

    /// [`Self::with_theme`] with `catalogs` registered: [`CHART_SHAPE`]'s
    /// colours make every scheme switch write the extension block, and every
    /// palette switch too (its series fall back to accent tokens).
    #[must_use]
    #[allow(
        clippy::too_many_arguments,
        reason = "with_theme's arguments, which base's workloads call, and the catalogs"
    )]
    pub fn with_catalogs(
        step: ThemeStep,
        width: u32,
        height: u32,
        scale: f32,
        theme: Theme,
        other_feel: &'static Feel,
        other_scheme: Scheme,
        catalogs: &[&'static Catalog],
    ) -> Self {
        let config = Config {
            nodes: 2 * KEYS,
            rows: 3 * KEYS + 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(width, height, scale);
        let (themes, feel, scheme, palette) = {
            let mut lease = unrooted.lease();
            let themes = theme.install_with(&mut lease, catalogs);
            let feel = themes.add_feel(&mut lease, other_feel);
            let scheme = themes.add_scheme(&mut lease, other_scheme);
            let other_palette = theme
                .palette()
                .derive("ab other accent")
                .with(Token::Accent, Srgb::hex(0x00_99_88));
            let palette = themes.add_palette(&mut lease, other_palette);
            (themes, feel, scheme, palette)
        };
        let colours: usize = catalogs.iter().map(|c| c.colours().len()).sum();
        let follows = catalogs
            .iter()
            .flat_map(|c| c.colours())
            .any(ColourSpec::reaches_accent);
        let phases = unrooted.root(themes.root(Board));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            themes,
            step,
            feel,
            scheme,
            palette,
            ext: (colours, if follows { colours } else { 0 }),
            flipped: false,
            bg: PaletteEntry { rgba: [0.0; 4] },
            initial_rows: Vec::new(),
        };
        let first = run(&mut load.phases, &mut load.delta);
        // Every key declares a segment and paints on the first frame. The
        // measured frames' counts are exact.
        assert!(first.lane(PAINT) >= KEYS as u64, "the board painted");
        load.initial_rows = load.delta.rows().to_vec();
        load.delta.reset();
        load
    }

    /// One frame: the switch, the frame, and its asserts. Returns what it
    /// visited, folded.
    ///
    /// # Panics
    ///
    /// When the frame did other than its step's work.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.switch();
        let visits = run(&mut self.phases, &mut self.delta);
        check(self.step, self.ext, &mut self.bg, visits, &self.delta);
        self.delta.reset();
        fold(visits)
    }

    /// The window's FULL replay: what the renderer's first frame draws.
    ///
    /// For a scene's setup, not a timed row: [`Phases::replay`] writes
    /// every segment from its records, while a FULL frame publishes kept
    /// runs, so a loop over this measures the plain write, not the FULL
    /// publish.
    pub fn replay(&self, delta: &mut FrameDelta) {
        self.phases.replay(delta);
        for write in &self.initial_rows {
            delta.write_row(write.id, write.row);
        }
    }

    /// One frame recorded into `delta` for a renderer, which the caller
    /// reset, with the asserts of [`Self::frame`].
    ///
    /// # Panics
    ///
    /// As [`Self::frame`].
    pub fn frame_into(&mut self, delta: &mut FrameDelta) {
        self.switch();
        let visits = run(&mut self.phases, delta);
        check(self.step, self.ext, &mut self.bg, visits, delta);
    }

    /// Switch the step's axis one way or back.
    fn switch(&mut self) {
        self.flipped = !self.flipped;
        let mut lease = self.phases.lease();
        let changed = match self.step {
            ThemeStep::Feel | ThemeStep::Override => {
                let feel = if self.flipped {
                    self.feel
                } else {
                    FeelId::INSTALLED
                };
                self.themes.set_feel(&mut lease, feel)
            }
            ThemeStep::Scheme => {
                let scheme = if self.flipped {
                    self.scheme
                } else {
                    SchemeId::INSTALLED
                };
                self.themes.set_scheme(&mut lease, scheme)
            }
            ThemeStep::Palette => {
                let palette = if self.flipped {
                    self.palette
                } else {
                    PaletteId::INSTALLED
                };
                self.themes.set_palette(&mut lease, palette)
            }
        };
        assert!(changed, "every frame switches");
        assert!(self.phases.wants_frame(), "a switch asks for a frame");
    }
}

/// Run `phases`' frame into `delta`: what it visited.
fn run(phases: &mut Phases, delta: &mut FrameDelta) -> Visits {
    let before = phases.visits();
    phases.frame(false, delta);
    phases.visits().since(before)
}

/// A [`ThemeLoad`] frame's positive controls, on what it visited and the
/// delta it recorded; `ext` the extension entries a scheme and a palette
/// switch write; `bg` the watched entry the last palette frame published.
fn check(
    step: ThemeStep,
    (ext_scheme, ext_palette): (usize, usize),
    bg: &mut PaletteEntry,
    visits: Visits,
    delta: &FrameDelta,
) {
    let painted = match step {
        ThemeStep::Feel => KEYS,
        ThemeStep::Override => PRIMARY_KEYS,
        ThemeStep::Scheme | ThemeStep::Palette => 0,
    };
    assert_eq!(
        visits.lane(PAINT),
        painted as u64,
        "Paint runs on the readers"
    );
    assert_eq!(visits.nodes_visited(), painted as u64, "no other lane runs");
    assert_eq!(
        delta.segments().len(),
        painted,
        "each repaint writes other records"
    );
    let writes = delta.palette_writes();
    let (first, count, watched) = match step {
        ThemeStep::Feel | ThemeStep::Override => {
            assert!(writes.is_empty(), "a feel switch writes no palette");
            return;
        }
        ThemeStep::Scheme => (
            ChromeBlock::AMBIENT.base(),
            CHROME_TOKENS + ACCENT_TOKENS + ext_scheme,
            Token::Bg as usize,
        ),
        ThemeStep::Palette => (AccentBlock::AMBIENT.base(), ACCENT_TOKENS + ext_palette, 0),
    };
    assert_eq!(writes.len(), 1, "one palette range");
    let write = &writes[0];
    assert_eq!(
        (write.first, write.count as usize),
        (u32::from(first), count),
        "the ambient blocks the switch writes, and the extension"
    );
    let entry = delta.palette_entries(write)[watched];
    assert_ne!(entry, *bg, "the published range differs");
    *bg = entry;
}

/// The board: [`KEYS`] keys in 25 rows of 40, about 1,356 by 846
/// points: inside the render scene's target (1,512 by 982) and the
/// 2,048-pixel square.
#[derive(PartialEq)]
struct Board;

impl Component for Board {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(4.0).show(|ui| {
            for row in 0..KEYS / ROW {
                ui.row().gap(4.0).key(row as u64).show(|ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let finish = if i % PRIMARY_EVERY == 0 {
                            Finish::Primary
                        } else {
                            Finish::Neutral
                        };
                        ui.add(Button::new(()).finish(finish).key(i as u64));
                    }
                });
            }
        });
    }
}

/// The leaves under a [`BuilderLoad`]'s root.
pub const LEAVES: usize = 10_000;

kui_core::state! {
    /// [`BuilderLoad`]'s state.
    struct Leaves {
        /// Read by the root's view alone: a re-run that changes no leaf.
        tick: Local<u64>,
    }
}

/// `widgets/reconcile_10k_equal`: [`LEAVES`] keyed leaves through [`Ui`].
///
/// A root component's view names each leaf, bound to its key. Per frame the
/// view re-runs and the builder compares every leaf's props, all equal: it is
/// `core/reconcile_10k_equal` through the builder (`Ui::key(..).add`, the
/// reconcile's `child_named`) instead of `kids.child`.
pub struct BuilderLoad {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Leaves>,
}

impl BuilderLoad {
    /// The window, past its first frame.
    #[must_use]
    pub fn new() -> Self {
        let config = Config {
            nodes: LEAVES + 8,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        let st = unrooted
            .lease()
            .insert_state(|cx| Leaves { tick: cx.local(0) });
        let phases = unrooted.root(Root::new(LeafList(st)));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
        };
        let first = run(&mut load.phases, &mut load.delta);
        assert!(first.lane(PAINT) >= LEAVES as u64, "every leaf painted");
        load.delta.reset();
        load
    }

    /// One frame: a tick, the root's view, every leaf compared equal.
    /// Returns what it visited, folded.
    ///
    /// # Panics
    ///
    /// When the frame did other than that: the view did not run, a leaf
    /// was not compared, or a leaf ran a lane.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.phases.lease().update(self.st, |leaves, marks| {
            leaves.tick.edit(marks, |t| *t += 1)
        });
        let visits = run(&mut self.phases, &mut self.delta);
        self.delta.reset();
        assert_eq!(visits.nodes_visited(), 1, "the root's view alone runs");
        assert_eq!(visits.compares(), LEAVES as u64, "every leaf is compared");
        fold(visits)
    }
}

impl Default for BuilderLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// [`BuilderLoad`]'s view.
#[derive(PartialEq)]
struct LeafList(StateId<Leaves>);

impl Component for LeafList {
    fn view(&self, ui: &mut Ui<'_>) {
        let _ = ui.read(&ui.state(self.0).tick);
        for key in 0..LEAVES as u64 {
            ui.add(Leaf(key).key(key));
        }
    }
}

/// A leaf's spec: plain node with a segment, matching `core/reconcile`'s
/// sibling spec. Paint runs only on a node with a segment.
const LEAF_SPEC: MountSpec = MountSpec::new(NodeKind::new(0)).segment(SegmentSpec {
    overlay: false,
    root: false,
});

/// A leaf whose Paint reads its props, as `core/reconcile`'s child does.
#[derive(Debug, PartialEq)]
struct Leaf(u64);

struct LeafBody {
    seen: u64,
}

impl Body for LeafBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.seen = rd.widget::<Leaf>().0;
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        LEAF_SPEC
    }

    fn make() -> LeafBody {
        LeafBody { seen: 0 }
    }
}

/// Rows an [`OwnedChurnLoad`] shows.
pub const CHURN_ROWS: usize = 100;
/// The nodes of each: the component, its box and a leaf.
const CHURN_ROW_NODES: u64 = 3;

kui_core::state! {
    /// [`OwnedChurnLoad`]'s state.
    struct Churn {
        /// The first row's key.
        first: Local<u64>,
    }
}

kui_core::state! {
    /// A [`Ticket`]'s own state.
    struct Punched {
        times: Local<u64>,
        any: Memo<bool>,
    }
}

/// `widgets/owned_state_churn_100`: rows with a state each, all replaced.
///
/// A column of [`CHURN_ROWS`] components, each with a state of its own (a
/// local and a memo), every one replaced each frame by one with another
/// key, as a list jumps past its window.
///
/// Per frame 300 nodes and 100 states go and as many come. Warm, they come
/// in the boxes of the ones that went: nothing is allocated.
pub struct OwnedChurnLoad {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Churn>,
    states: usize,
}

impl OwnedChurnLoad {
    /// The window, past its first frame.
    #[must_use]
    pub fn new() -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let st = unrooted
            .lease()
            .insert_state(|cx| Churn { first: cx.local(0) });
        let phases = unrooted.root(Root::new(Tickets(st)));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            states: 1 + CHURN_ROWS,
        };
        run(&mut load.phases, &mut load.delta);
        load.delta.reset();
        load
    }

    /// One frame: every row replaced. Returns what it visited, folded.
    ///
    /// # Panics
    ///
    /// When the frame did other than that: a row was kept, or one did not
    /// build and paint, or a state outlived its row.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.phases.lease().update(self.st, |churn, marks| {
            churn.first.edit(marks, |first| *first += CHURN_ROWS as u64)
        });
        let visits = run(&mut self.phases, &mut self.delta);
        self.delta.reset();
        let rows = CHURN_ROWS as u64;
        assert_eq!(
            visits.lane(BUILD),
            1 + rows * CHURN_ROW_NODES,
            "the page and each row's nodes are new"
        );
        assert_eq!(visits.lane(PAINT), rows, "each row's leaf painted");
        assert_eq!(self.phases.state_count(), self.states, "a state a row");
        fold(visits)
    }
}

impl Default for OwnedChurnLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// [`OwnedChurnLoad`]'s view.
#[derive(PartialEq)]
struct Tickets(StateId<Churn>);

impl Component for Tickets {
    fn view(&self, ui: &mut Ui<'_>) {
        let first = *ui.read(&ui.state(self.0).first);
        ui.column().show(|ui| {
            for key in first..first + CHURN_ROWS as u64 {
                ui.add(Ticket(key).key(key));
            }
        });
    }
}

/// One row: a leaf in a box, over a state of its own that its view reads.
#[derive(PartialEq)]
struct Ticket(u64);

impl Component for Ticket {
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        cx.state(|s| Punched {
            times: s.local(0),
            any: s.memo(|rd, st: StateId<Punched>| *rd.local(&rd.state(st).times) > 0),
        });
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let punched = ui.own::<Punched>();
        let any = *ui.memo(&ui.state(punched).any);
        let height = if any { 24.0 } else { 16.0 };
        ui.sized(SizedBox::fixed(Size::new(240.0, height)))
            .show(|ui| {
                ui.add(Leaf(self.0));
            });
    }
}

kui_core::state! {
    /// [`RebindLoad`]'s state.
    struct Clicks {
        /// Read by the root's view alone: each frame's write re-runs it.
        tick: Local<u64>,
        /// What every button's action counts. No frame fires one.
        clicks: Local<u64>,
    }
}

/// The buttons' action: count a click.
fn click(clicks: &mut Clicks, marks: &mut Marks) {
    clicks.clicks.edit(marks, |n| *n = n.wrapping_add(1));
}

/// Every button's label: a shared payload, so a compare reads its pointer.
const REBIND_LABEL: &str = "Go";

/// What a [`RebindLoad`] frame changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebindStep {
    /// `widgets/rebind_1k_buttons`: nothing. Every button is named again
    /// with equal props, and its node runs no lane.
    Equal,
    /// `widgets/rebind_1k_buttons_one_changed`, the control: button 0's
    /// finish alternates between Neutral and Primary, so its node runs its
    /// lanes again and the other 999 compare equal.
    OneChanged,
}

/// `widgets/rebind_1k_buttons` and its control: [`KEYS`] labelled
/// buttons, each with an [`Action::on`], in rows of 40 under a root
/// component whose view reads a tick.
///
/// Per frame the tick changes, the root's view re-runs, and the builder
/// rebinds every button: one props compare each (the label, its style,
/// the action, the finish, the look). It is the compare path a change to
/// widget props, actions or the builder reshapes. Every label is the one
/// shared `&'static str`, so a label compare returns on its pointer: the
/// rows time that compare, not a byte compare of distinct labels.
pub struct RebindLoad {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Clicks>,
    step: RebindStep,
}

impl RebindLoad {
    /// The buttons in a 2,048-pixel square at scale 1 on the neutral
    /// `probe` theme, their labels shaped from `fonts`, past the first
    /// frame.
    #[must_use]
    pub fn new(step: RebindStep, fonts: Arc<FontLibrary>) -> Self {
        Self::with_theme(step, fonts, probe::THEME)
    }

    /// [`Self::new`] on `theme`.
    ///
    /// # Panics
    ///
    /// When the first frame does not paint every button.
    #[must_use]
    pub fn with_theme(step: RebindStep, fonts: Arc<FontLibrary>, theme: Theme) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).max_lines(1));
        let config = Config {
            nodes: 2 * KEYS,
            rows: 3 * KEYS + 64,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let st = lease.insert_state(|cx| Clicks {
                tick: cx.local(0),
                clicks: cx.local(0),
            });
            (themes, st)
        };
        let phases = unrooted.root(themes.root(Buttons { st, style, step }));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            step,
        };
        let first = run(&mut load.phases, &mut load.delta);
        assert!(first.lane(PAINT) >= KEYS as u64, "every button painted");
        load.delta.reset();
        load
    }

    /// One frame: a tick, the root's view, every button rebound. Returns
    /// what it visited, folded.
    ///
    /// # Panics
    ///
    /// When the frame did other than its step's work: the view did not
    /// run, a node was not compared, or a button other than the changed
    /// one ran a lane or wrote its segment.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.phases.lease().update(self.st, |clicks, marks| {
            clicks.tick.edit(marks, |t| *t += 1)
        });
        let visits = run(&mut self.phases, &mut self.delta);
        check_rebind(self.step, visits, &self.delta);
        self.delta.reset();
        fold(visits)
    }
}

/// The nodes a [`RebindLoad`]'s view names: the column, its rows and the
/// buttons.
pub const REBIND_NODES: u64 = (1 + KEYS / ROW + KEYS) as u64;

/// A [`RebindLoad`] frame's positive controls: the root's view ran and
/// compared every node it names, and each lane visited exactly the nodes
/// the step's change reaches. With equal props no button runs a lane; with
/// one finish changed that button alone runs Measure (its size comes out
/// the same, so nothing climbs), Paint and Props (its chassis rows), and
/// writes its segment.
fn check_rebind(step: RebindStep, visits: Visits, delta: &FrameDelta) {
    assert_eq!(visits.compares(), REBIND_NODES, "every node is compared");
    let lanes = [BUILD, MEASURE, PLACE, PAINT, PROPS, SEMANTICS].map(|lane| visits.lane(lane));
    let (expected, segments) = match step {
        RebindStep::Equal => ([1, 0, 0, 0, 0, 0], 0),
        RebindStep::OneChanged => ([1, 1, 0, 1, 1, 0], 1),
    };
    assert_eq!(
        lanes, expected,
        "the visits of Build, Measure, Place, Paint, Props and Semantics"
    );
    assert_eq!(visits.nodes_visited(), expected.iter().sum::<u64>());
    assert_eq!(delta.segments().len(), segments, "the segments written");
}

/// [`RebindLoad`]'s view.
#[derive(PartialEq)]
struct Buttons {
    st: StateId<Clicks>,
    style: StyleId,
    step: RebindStep,
}

impl Component for Buttons {
    fn view(&self, ui: &mut Ui<'_>) {
        let tick = *ui.read(&ui.state(self.st).tick);
        let flip = self.step == RebindStep::OneChanged && tick % 2 == 1;
        let on_click = Action::on(self.st, click);
        ui.column().gap(4.0).show(|ui| {
            for row in 0..KEYS / ROW {
                ui.row().gap(4.0).key(row as u64).show(|ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let finish = if i == 0 && flip {
                            Finish::Primary
                        } else {
                            Finish::Neutral
                        };
                        let button =
                            Button::labeled(REBIND_LABEL, self.style, on_click).finish(finish);
                        ui.add(button.key(i as u64));
                    }
                });
            }
        });
    }
}

/// What a frame visited, folded into one word for `black_box`.
fn fold(visits: Visits) -> u64 {
    visits.total() + (visits.compares() << 20) + (visits.skips() << 40)
}

/// Probe key recipe with a `MOTION_MS` (600 ms) scale-return ease for
/// [`ReleaseEaseLoad`] (`widgets/release_ease_1k`, `WM1 P2`).
static EASE_KEY: Recipe = Recipe {
    press: Press {
        scale: 0.96,
        dy: 0.0,
    },
    motion: [
        Transition::INSTANT,
        Transition {
            ms: MOTION_MS,
            curve: Curve::EaseOut,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};

static EASE_FEEL: Feel = probe::FEEL
    .derive("bench release ease")
    .part(Part::KEY, &EASE_KEY);

/// `widgets/release_ease_1k` (`WM1 P2`): one key easing its press-release
/// scale among 1,000 mounted keys (`3,000+` live rows).
///
/// Each measured frame advances planned sample time by 100 us inside the
/// 600 ms ease (never settling within 2,460 warmup+measured frames; re-arms
/// only past 5,000 steps), asserting exactly `1` `Props` visit, `0` `Paint`
/// visits, `1` `RowWrite`, and `0` segment writes per frame.
pub struct ReleaseEaseLoad {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    target_pt: Point,
    now: Instant,
    step: u32,
}

/// The 1,000-key board with [`EASE_FEEL`] past its first frame at the time
/// it returns.
fn ease_board() -> (Phases, FrameDelta, Instant) {
    let config = Config {
        nodes: 2 * KEYS,
        rows: 3 * KEYS + 64,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
    let theme = Theme::new(probe::SCHEME, probe::PALETTE, &EASE_FEEL);
    let themes = theme.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(Board));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();
    (phases, delta, t0)
}

/// Queue a press and release at `at`.
fn tap(pending: &mut Pending, at: Point, t: Instant) {
    let (button, modifiers, stamp) = (Pointer::Primary, Modifiers::NONE, Stamp::at(t));
    pending.push(Input::Move { at, stamp });
    pending.push(Input::Down {
        button,
        at,
        modifiers,
        stamp,
    });
    pending.push(Input::Up {
        button,
        at,
        modifiers,
        stamp,
    });
}

impl ReleaseEaseLoad {
    /// The 1,000-key board past its first frame with key #999 mid-release.
    #[must_use]
    pub fn new() -> Self {
        let (phases, delta, t0) = ease_board();
        // Pick the last mounted Button (highest row index among 1,000 keys).
        let target = *buttons(&phases).last().expect("board mounts buttons");
        let target_pt = center_of(&phases, target);
        let mut load = Self {
            phases,
            delta,
            pending: Pending::new(),
            target_pt,
            now: t0,
            step: 0,
        };
        load.arm();
        load
    }

    fn arm(&mut self) {
        self.now += Duration::from_millis(1);
        let t = self.now;
        tap(&mut self.pending, self.target_pt, t);
        self.phases.dispatch(&mut self.pending, t);
        self.phases.frame_sampled(false, t, &mut self.delta);
        self.delta.reset();
        assert_eq!(self.phases.active_animations(), 1, "release ease armed");
        self.step = 0;
    }

    /// One mid-flight sampled ease frame.
    ///
    /// # Panics
    ///
    /// When the frame visits other than the 1 animating key's `Props` lane or
    /// writes other than 1 row and 0 segments.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        if self.step >= 5_000 {
            self.arm();
        }
        self.step += 1;
        self.now += Duration::from_micros(100);
        let before = self.phases.visits();
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        assert_eq!(visits.lane(PROPS), 1, "1 easing key runs Props");
        assert_eq!(visits.nodes_visited(), 1, "no other lane or node runs");
        assert_eq!(self.delta.rows().len(), 1, "1 affine row write");
        assert!(self.delta.segments().is_empty(), "0 segment writes");
        self.delta.reset();
        fold(visits)
    }
}

impl Default for ReleaseEaseLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// [`Board`] with a spinner over it.
#[derive(PartialEq)]
struct Waiting;

impl Component for Waiting {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().show(|ui| {
            ui.add(Spinner::new());
            ui.add(Board);
        });
    }
}

/// `widgets/spinner_tick`: one spinner going round on the page of the
/// 1,000-key board, a 120 Hz refresh a frame, in the window's share alone
/// (`render/spinner_tick` is the renderer's).
///
/// Each frame asserts exactly one Paint and no other lane or node, and one
/// segment written.
pub struct SpinnerLoad {
    phases: Phases,
    delta: FrameDelta,
    now: Instant,
}

impl SpinnerLoad {
    /// The board past its first frame, the spinner past its delay and its
    /// fade-in.
    #[must_use]
    pub fn new() -> Self {
        let config = Config {
            nodes: 2 * KEYS,
            rows: 3 * KEYS + 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let themes = probe::THEME.install(&mut unrooted.lease());
        let mut load = Self {
            phases: unrooted.root(themes.root(Waiting)),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            now: Instant::now(),
        };
        for at in [0, 300, 600] {
            let now = load.now + Duration::from_millis(at);
            load.delta.reset();
            load.phases.frame_sampled(at == 0, now, &mut load.delta);
        }
        load.now += Duration::from_millis(600);
        load.delta.reset();
        load
    }

    /// One refresh.
    ///
    /// # Panics
    ///
    /// When the frame does other than paint the spinner and write it.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.now += Duration::from_nanos(8_333_333);
        let before = self.phases.visits();
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        assert_eq!(visits.lane(PAINT), 1, "the spinner paints");
        assert_eq!(visits.nodes_visited(), 1, "no other lane or node runs");
        assert_eq!(self.delta.segments().len(), 1, "its segment is written");
        self.delta.reset();
        fold(visits)
    }
}

impl Default for SpinnerLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// [`Board`] with a busy bar over it.
#[derive(PartialEq)]
struct Busy;

impl Component for Busy {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().show(|ui| {
            ui.add(BusyBar::new());
            ui.add(Board);
        });
    }
}

/// `widgets/busy_bar_tick`: one busy bar as wide as the page of the
/// 1,000-key board, a frame at each of its wakes: each moves its part a
/// device pixel or more.
///
/// Each frame asserts exactly one Paint and one Props of one node, no
/// segment written (its records stay the same) and its two rows written.
pub struct BusyBarLoad {
    phases: Phases,
    delta: FrameDelta,
}

impl BusyBarLoad {
    /// The board past its first frame, the bar past its delay and its
    /// fade-in.
    #[must_use]
    pub fn new() -> Self {
        let config = Config {
            nodes: 2 * KEYS,
            rows: 3 * KEYS + 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let themes = probe::THEME.install(&mut unrooted.lease());
        let mut load = Self {
            phases: unrooted.root(themes.root(Busy)),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
        };
        let now = Instant::now();
        for at in [0, 300, 600] {
            load.delta.reset();
            let at = now + Duration::from_millis(at);
            load.phases.frame_sampled(at == now, at, &mut load.delta);
        }
        load.delta.reset();
        load
    }

    /// The frame of the bar's next wake.
    ///
    /// # Panics
    ///
    /// When the bar asks for no frame, or the frame does other than paint
    /// it and write its rows.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        let wake = self.phases.next_paint_wake().expect("the bar's next step");
        let before = self.phases.visits();
        self.phases.frame_sampled(false, wake, &mut self.delta);
        let visits = self.phases.visits().since(before);
        assert_eq!(
            (visits.lane(PAINT), visits.lane(PROPS)),
            (1, 1),
            "the bar paints"
        );
        assert_eq!(visits.nodes_visited(), 2, "no other lane or node runs");
        assert_eq!(self.delta.segments().len(), 0, "its records stay");
        assert_eq!(self.delta.rows().len(), 2, "its rows are written");
        self.delta.reset();
        fold(visits)
    }
}

impl Default for BusyBarLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// `widgets/release_burst_1k` (perfcheck; council item 1, review S1): all
/// 1,000 keys release in one ingest.
///
/// Each frame retargets every key's press ease as the chassis' release does
/// (staged, review N3), alternately back toward rest and in again, so each
/// retarget replaces a live shot, and the frame before stamped all 1,000
/// with one start; the frame stamps and runs all of them.
///
/// Each frame asserts exactly `1,000` `Props` visits, no other lane or
/// node, `1,000` row writes, and no segment write.
pub struct ReleaseBurstLoad {
    phases: Phases,
    delta: FrameDelta,
    keys: Vec<NodeId>,
    now: Instant,
    to: f32,
}

impl ReleaseBurstLoad {
    /// The 1,000-key board with every key pressed and released once, its
    /// release eases stamped by one frame.
    ///
    /// # Panics
    ///
    /// When the board does not mount 1,000 keys or a release does not ease.
    #[must_use]
    pub fn new() -> Self {
        let (mut phases, mut delta, mut now) = ease_board();
        let keys = buttons(&phases);
        assert_eq!(keys.len(), KEYS, "the board mounts 1,000 keys");
        let mut pending = Pending::new();
        for &key in &keys {
            now += Duration::from_micros(10);
            tap(&mut pending, center_of(&phases, key), now);
            phases.dispatch(&mut pending, now);
        }
        now += Duration::from_millis(1);
        phases.frame_sampled(false, now, &mut delta);
        delta.reset();
        assert_eq!(phases.active_animations(), KEYS, "every key eases");
        Self {
            phases,
            delta,
            keys,
            now,
            to: 1.0,
        }
    }

    /// One frame after a 1,000-key release burst.
    ///
    /// # Panics
    ///
    /// When the frame visits other than the 1,000 keys' `Props` lanes or
    /// writes other than 1,000 rows and no segment.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.now += Duration::from_micros(100);
        let release = EASE_KEY.motion[1];
        let duration = Duration::from_millis(u64::from(release.ms));
        let mut lease = self.phases.lease();
        for &key in &self.keys {
            let curve = release.curve.to_core();
            lease.retarget_track(
                key,
                CH_PRESS,
                Activity::Decorative,
                0.0,
                self.to,
                duration,
                curve,
            );
        }
        self.to = 1.0 - self.to;
        let before = self.phases.visits();
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        assert_eq!(visits.lane(PROPS), KEYS as u64, "every key runs Props");
        assert_eq!(visits.nodes_visited(), KEYS as u64, "no other lane or node");
        assert_eq!(self.delta.rows().len(), KEYS, "1,000 affine row writes");
        assert!(self.delta.segments().is_empty(), "0 segment writes");
        self.delta.reset();
        fold(visits)
    }
}

impl Default for ReleaseBurstLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// Keys in [`FeelAmbientSwitchLoad`]'s scope.
pub const SWITCH_KEYS: usize = 2_000;
/// Every this many keys, one is Primary, the finish
/// [`AMBIENT_SWITCH_FEEL`] drifts: 50 of the 2,000.
const SWITCH_PRIMARY_EVERY: usize = 40;
/// The Primary keys: the drifts the ambient feel starts.
pub const SWITCH_DRIFTS: usize = SWITCH_KEYS / SWITCH_PRIMARY_EVERY;

/// [`FeelAmbientSwitchLoad`]'s drift on a Primary key at rest: eight
/// particles a 2 s period (400 of the band's 4,096 for 50 keys).
static SWITCH_DRIFT: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 8,
            speed: [6.0, 18.0],
            cone: [240.0, 300.0],
            gravity: -4.0,
            drag: 1.0,
            size: [6.0, 2.0],
            fade: FxCurve::EaseOut,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_000,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};

static SWITCH_DRIFT_FX: EffectSet = EffectSet::NONE.ambient(&SWITCH_DRIFT);

/// The probe feel with a drift on its Primary key alone: a switch to it
/// from the probe feel changes the ambient table and no recipe.
static AMBIENT_SWITCH_FEEL: Feel =
    probe::FEEL
        .derive("bench ambient switch")
        .fx(Part::KEY, Finish::Primary, &SWITCH_DRIFT_FX);

const _: () = assert!(AMBIENT_SWITCH_FEEL.fits());

/// `widgets/feel_ambient_switch_2k` (perfcheck; WFX2 review B1).
///
/// A scope of [`SWITCH_KEYS`] keys in rows of 40, one in forty Primary,
/// whose feel switches each frame between the probe feel (no ambient) and
/// `AMBIENT_SWITCH_FEEL` (a drift on the Primary key).
///
/// Each switch changes the scope's ambient table and no recipe, so no
/// Paint or Measure runs: the switch asks one full `Props` pass
/// (`Scope::hold`), every node's `Props` runs, and the [`SWITCH_DRIFTS`]
/// Primary keys start their drifts (or retire them). Each frame is sampled
/// at a planned time one 120 Hz refresh on, with `delta.target` set as the
/// host sets it.
///
/// Each frame asserts one `Props` visit per mounted node and no other lane,
/// and 50 live drifts after an ambient frame, none after an idle one.
pub struct FeelAmbientSwitchLoad {
    phases: Phases,
    delta: FrameDelta,
    /// Mounted nodes: the `Props` pass's visits.
    nodes: u64,
    themes: Themes,
    ambient: FeelId,
    flipped: bool,
    t0: Instant,
    tick: u64,
}

impl FeelAmbientSwitchLoad {
    /// The 2,000-key scope under the probe feel past its first frame.
    ///
    /// # Panics
    ///
    /// When the first frame does not paint every key.
    #[must_use]
    pub fn new() -> Self {
        let config = Config {
            nodes: 2 * SWITCH_KEYS,
            rows: 3 * SWITCH_KEYS + 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let (themes, ambient) = {
            let mut lease = unrooted.lease();
            let themes = probe::THEME.install(&mut lease);
            let ambient = themes.add_feel(&mut lease, &AMBIENT_SWITCH_FEEL);
            (themes, ambient)
        };
        let mut phases = unrooted.root(themes.root(SwitchBoard));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        delta.target = PresentTime {
            host_ns: SWITCH_T0_NS,
        };
        let t0 = Instant::now();
        let before = phases.visits();
        phases.frame_sampled(true, t0, &mut delta);
        assert!(
            phases.visits().since(before).lane(PAINT) >= SWITCH_KEYS as u64,
            "the scope painted"
        );
        delta.reset();
        let nodes = phases.nodes().len() as u64;
        assert!(nodes > SWITCH_KEYS as u64, "the keys and their rows");
        Self {
            phases,
            delta,
            nodes,
            themes,
            ambient,
            flipped: false,
            t0,
            tick: 0,
        }
    }

    /// One feel switch and its frame. Returns what it visited, folded.
    ///
    /// # Panics
    ///
    /// When the frame did other than run every node's `Props` once and start
    /// or retire the Primary keys' drifts.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.flipped = !self.flipped;
        let feel = if self.flipped {
            self.ambient
        } else {
            FeelId::INSTALLED
        };
        assert!(
            self.themes.set_feel(&mut self.phases.lease(), feel),
            "every frame switches"
        );
        self.tick += 1;
        let at_ns = self.tick * TICK_NS;
        self.delta.target = PresentTime {
            host_ns: SWITCH_T0_NS + at_ns,
        };
        let before = self.phases.visits();
        self.phases.frame_sampled(
            false,
            self.t0 + Duration::from_nanos(at_ns),
            &mut self.delta,
        );
        let visits = self.phases.visits().since(before);
        assert_eq!(visits.lane(PROPS), self.nodes, "a full Props pass");
        assert_eq!(visits.nodes_visited(), self.nodes, "no other lane runs");
        let live = self.phases.lease().band().stats().live_emitters;
        let drifts = if self.flipped { SWITCH_DRIFTS } else { 0 };
        assert_eq!(
            live, drifts,
            "the Primary keys drift under the ambient feel"
        );
        self.delta.reset();
        fold(visits)
    }
}

impl Default for FeelAmbientSwitchLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// One refresh of a 120 Hz display, in nanoseconds.
const TICK_NS: u64 = 8_333_333;

/// [`FeelAmbientSwitchLoad`]'s first planned present time: a host supplies
/// one on every sampled frame, the first included.
const SWITCH_T0_NS: u64 = 1_000_000_000;

/// [`FeelAmbientSwitchLoad`]'s scope: [`SWITCH_KEYS`] keys in 50 rows of
/// 40, one in forty Primary, all inside the 2,048-pixel square.
#[derive(PartialEq)]
struct SwitchBoard;

impl Component for SwitchBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(2.0).show(|ui| {
            for row in 0..SWITCH_KEYS / ROW {
                ui.row().gap(2.0).key(row as u64).show(|ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let finish = if i % SWITCH_PRIMARY_EVERY == 0 {
                            Finish::Primary
                        } else {
                            Finish::Neutral
                        };
                        ui.add(Button::new(()).finish(finish).key(i as u64));
                    }
                });
            }
        });
    }
}

/// The board's buttons in mount order.
fn buttons(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    let mut found = Vec::new();
    while let Some(id) = stack.pop() {
        if phases.body::<ButtonBody<()>>(id).is_some() {
            found.push(id);
        }
        if let Some(children) = nodes.children(id) {
            let kids: Vec<NodeId> = children.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    found
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let nodes = phases.nodes();
    let [_, _, w, h] = phases.rect(node).expect("rect");
    let (mut ox, mut oy) = (0.0, 0.0);
    let mut cur = Some(node);
    while let Some(id) = cur {
        let r = phases.rect(id).expect("rect");
        ox += r[0];
        oy += r[1];
        cur = nodes.node(id).and_then(|n| n.parent());
    }
    Point::new(ox + 0.5 * w, oy + 0.5 * h)
}

#[derive(PartialEq)]
struct ScrollBoard {
    count: usize,
    scroll: StateId<ScrollState>,
    width: f32,
    height: f32,
}

impl Component for ScrollBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        let cols = if self.count <= 200 { 2 } else { 10 };
        let rows = self.count.div_ceil(cols);
        ui.sized(SizedBox::fixed(Size::new(self.width, self.height)))
            .show(|ui| {
                ui.scroll(self.scroll).show(|ui| {
                    ui.column().gap(4.0).show(|ui| {
                        for row in 0..rows {
                            let start = row * cols;
                            let end = (start + cols).min(self.count);
                            ui.row().gap(4.0).key(row as u64).show(|ui| {
                                for i in start..end {
                                    let finish = if i % PRIMARY_EVERY == 0 {
                                        Finish::Primary
                                    } else {
                                        Finish::Neutral
                                    };
                                    ui.add(Button::new(()).finish(finish).key(i as u64));
                                }
                            });
                        }
                    });
                });
            });
    }
}

/// `render/scroll_keys_{100,1k}` (`WM1 N1`): a clipped scroll viewport holding
/// `count` resting keys (`3 * count` key rows under the scroll row), scrolled
/// by 1 logical point per frame.
pub struct ScrollKeysLoad {
    phases: Phases,
    scroll: StateId<ScrollState>,
    initial_rows: Vec<RowWrite>,
    step: u32,
}

impl ScrollKeysLoad {
    /// Mount `count` resting keys inside a clipped vertical scroll viewport
    /// matching `(width, height, scale)` under `theme`.
    #[must_use]
    pub fn with_theme(count: usize, width: u32, height: u32, scale: f32, theme: Theme) -> Self {
        let config = Config {
            nodes: 2 * count + 128,
            rows: 3 * count + 128,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(width, height, scale);
        let (themes, scroll) = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let scroll = lease.insert_state(ScrollState::new);
            (themes, scroll)
        };
        let mut phases = unrooted.root(themes.root(ScrollBoard {
            count,
            scroll,
            width: width as f32 / scale,
            height: height as f32 / scale,
        }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        let first = run(&mut phases, &mut delta);
        assert!(
            first.lane(PAINT) >= count as u64,
            "all scrolled keys painted"
        );
        {
            let lease = phases.lease();
            let extent = ScrollState::extent(&lease, scroll);
            assert!(
                extent.content.height >= extent.viewport.height + 200.0,
                "scroll board must overflow vertically for 1..=120 pt ping-pong (content={}, viewport={})",
                extent.content.height,
                extent.viewport.height,
            );
        }
        let initial_rows = delta.rows().to_vec();
        Self {
            phases,
            scroll,
            initial_rows,
            step: 0,
        }
    }

    /// Replay the initial FULL frame including all resting chassis rows.
    ///
    /// For a scene's setup, not a timed row, as the window's replay above.
    pub fn replay(&self, delta: &mut FrameDelta) {
        self.phases.replay(delta);
        for write in &self.initial_rows {
            delta.write_row(write.id, write.row);
        }
    }

    /// Advance the vertical scroll offset by 1 logical point and record into
    /// `delta`, asserting strictly 1 `Props` visit (`ScrollPort`), 1 `RowWrite`,
    /// and 0 `SegmentWrite`s.
    ///
    /// # Panics
    ///
    /// When the scroll frame paints any segment or writes other than 1 row.
    pub fn frame_into(&mut self, delta: &mut FrameDelta) {
        // Ping-pong within 1..=120 pt so every frame changes offset in bounds.
        let phase = self.step % 238;
        let y = if phase < 120 {
            (phase + 1) as f32
        } else {
            (239 - phase) as f32
        };
        self.step = self.step.wrapping_add(1);
        {
            let mut lease = self.phases.lease();
            ScrollState::set_offset(&mut lease, self.scroll, 0.0, y);
            assert_eq!(
                ScrollState::shown_offset(&lease, self.scroll, ScrollAxes::Vertical)[1],
                y,
                "scroll offset must not clamp to max_offset"
            );
        }
        let visits = run(&mut self.phases, delta);
        assert_eq!(visits.lane(PROPS), 1, "only ScrollPort Props runs");
        assert_eq!(visits.nodes_visited(), 1, "no other node or lane runs");
        assert_eq!(delta.rows().len(), 1, "exactly 1 scroll row write");
        assert!(delta.segments().is_empty(), "0 segment writes on scroll");
    }
}

/// Which `WT2` scheme cross-fade bench row [`SchemeFadeLoad`] measures (`S5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemeFadeStep {
    /// `widgets/scheme_fade_start_1k`: flips dark <-> light scheme (`180 ms`
    /// `SCHEME_FADE`) across ambient chrome/accent + 3 following fixed blocks
    /// (5 concurrent fades, 245 slots) and steps its first sampled frame.
    Start,
    /// `widgets/scheme_fade_frame_1k`: one mid-flight sampled frame advancing
    /// those 5 concurrent fading blocks (245 slots) with 0 node visits, 0
    /// segment writes, and 0 heap allocations.
    Frame,
}

/// `widgets/scheme_fade_{start,frame}_1k` (`WT2 S5`): 1,000-key scheme fade load.
///
/// Mounts ambient chrome/accent plus 3 scheme-following fixed blocks
/// (`fixed_chrome_pair`, `fixed_accent_pair`, and scheme-following
/// `fixed_accent` = 5 active fading blocks, 245 slots total).
pub struct SchemeFadeLoad {
    phases: Phases,
    themes: Themes,
    light_scheme: SchemeId,
    step_kind: SchemeFadeStep,
    delta: FrameDelta,
    now: Instant,
    bg: PaletteEntry,
    flipped: bool,
    step: u32,
}

impl SchemeFadeLoad {
    const FADE_BLOCKS: usize = 5;

    /// Mount the 1,000-key board on `theme`, register `other_scheme` as a
    /// light-polarity counterpart plus 3 scheme-following fixed blocks, and
    /// warm up one full cross-fade cycle so steady frames allocate zero bytes.
    #[must_use]
    pub fn with_theme(step_kind: SchemeFadeStep, theme: Theme, other_scheme: Scheme) -> Self {
        let config = Config {
            nodes: 2 * KEYS,
            rows: 3 * KEYS + 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let light = other_scheme
            .derive("bench fade light")
            .with_dark(false)
            .with(Token::Bg, Srgb::hex(0xf0_ee_e8))
            .with(Token::Bay, Srgb::hex(0xe4_e1_d9));
        let pair_dark = theme
            .scheme()
            .derive("bench pair dark")
            .with(Token::Bg, Srgb::hex(0x18_1c_24));
        let pair_light = light
            .derive("bench pair light")
            .with(Token::Bg, Srgb::hex(0xe8_e5_de));
        let alt_pal = theme
            .palette()
            .derive("bench alt")
            .with(Token::Accent, Srgb::hex(0x00_99_88));

        let (themes, light_scheme) = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let light_id = themes.add_scheme(&mut lease, light);
            let pd = themes.add_scheme(&mut lease, pair_dark);
            let pl = themes.add_scheme(&mut lease, pair_light);
            let ap = themes.add_palette(&mut lease, alt_pal);
            let _ = themes
                .fixed_chrome_pair(&mut lease, pd, pl)
                .expect("pair chrome fits");
            let _ = themes
                .fixed_accent_pair(&mut lease, None, pd, pl)
                .expect("pair accent fits");
            let _ = themes
                .fixed_accent(&mut lease, Some(ap), None)
                .expect("scheme-following accent fits");
            let dur = match step_kind {
                SchemeFadeStep::Start => Themes::SCHEME_FADE,
                SchemeFadeStep::Frame => Duration::from_millis(600),
            };
            themes.set_crossfade(&mut lease, dur);
            (themes, light_id)
        };

        let mut phases = unrooted.root(themes.root(Board));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        let mut now = Instant::now();
        phases.frame_sampled(true, now, &mut delta);
        delta.reset();

        // Warm up one complete dark -> light -> dark cycle so the lazy
        // `PaletteFades` buffer is allocated before timed rounds begin.
        for target in [light_scheme, SchemeId::INSTALLED] {
            assert!(themes.set_scheme(&mut phases.lease(), target));
            now += Duration::from_millis(16);
            phases.frame_sampled(false, now, &mut delta);
            delta.reset();
            now += Duration::from_secs(1);
            phases.frame_sampled(false, now, &mut delta);
            delta.reset();
        }
        assert!(!phases.wants_frame(), "warmup fade settled");

        let mut load = Self {
            phases,
            themes,
            light_scheme,
            step_kind,
            delta,
            now,
            bg: theme.scheme().entries()[Token::Bg as usize],
            flipped: false,
            step: 0,
        };
        if step_kind == SchemeFadeStep::Frame {
            load.arm_mid_fade();
        }
        load
    }

    fn arm_mid_fade(&mut self) {
        self.flipped = !self.flipped;
        let target = if self.flipped {
            self.light_scheme
        } else {
            SchemeId::INSTALLED
        };
        assert!(self.themes.set_scheme(&mut self.phases.lease(), target));
        self.now += Duration::from_millis(16);
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        self.delta.reset();
        assert_eq!(
            self.phases.active_animations(),
            Self::FADE_BLOCKS,
            "all 5 scheme-following blocks fading"
        );
        self.step = 0;
    }

    /// Run one measured frame (`Start`: scheme switch + first sampled frame;
    /// `Frame`: one mid-flight sampled interpolation frame).
    ///
    /// # Panics
    ///
    /// When any node runs, any segment is written, fewer than 5 fades stay
    /// active, or `Token::Bg` fails to advance.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        let before = self.phases.visits();
        match self.step_kind {
            SchemeFadeStep::Start => {
                self.flipped = !self.flipped;
                let target = if self.flipped {
                    self.light_scheme
                } else {
                    SchemeId::INSTALLED
                };
                assert!(
                    self.themes.set_scheme(&mut self.phases.lease(), target),
                    "every start frame flips scheme"
                );
                self.now += Duration::from_millis(16);
            }
            SchemeFadeStep::Frame => {
                if self.step >= 5_000 {
                    self.arm_mid_fade();
                }
                self.step += 1;
                self.now += Duration::from_micros(100);
            }
        }
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        assert_eq!(visits.nodes_visited(), 0, "palette fade visits 0 nodes");
        assert!(
            self.delta.segments().is_empty(),
            "palette fade writes 0 segments"
        );
        assert_eq!(
            self.phases.active_animations(),
            Self::FADE_BLOCKS,
            "5 fading blocks active"
        );
        let writes = self.delta.palette_writes();
        assert!(!writes.is_empty(), "palette fade publishes dirty slots");
        let bg = self.delta.palette_entries(&writes[0])[Token::Bg as usize];
        assert_ne!(bg, self.bg, "Token::Bg advances every fading frame");
        self.bg = bg;
        self.delta.reset();
        fold(visits)
    }
}

// ---------------------------------------------------------------------------
// `widgets/feel_switch_parts` (MT-D6 §11 test 11): scope holding every one of
// the 26 parts across all 5 finishes (plus all 4 positions × 2 axes on every
// positioned part) switching feels with 0 allocations and exact Paint visits.
// ---------------------------------------------------------------------------

const ALT_OUTSIDE_RING: &[Layer] = &[Layer::Ring {
    grow: 3.0,
    width: 2.5,
    token: Token::Success,
}];
const ALT_FLUSH_RING: &[Layer] = &[Layer::Ring {
    grow: 0.0,
    width: 2.5,
    token: Token::Success,
}];

/// Every part the board mounts, catalog 0's and the panels catalog's,
/// in the order the board was laid out in when all 26 were catalog 0's.
static BENCH_PARTS: [Part; BENCH_PART_COUNT] = [
    Part::KEY,
    Part::FOCUS_RING,
    Part::FIELD_RING,
    Part::BASE,
    Part::SUNKEN,
    Part::RAISED,
    Part::FLOAT,
    Part::ROW,
    panels::HALF_ROW,
    panels::CENTER_CELL,
    Part::ROW_MARK,
    Part::TABLE_HEAD,
    Part::MICRO_KEY,
    Part::SEGMENT_GROUP_IN_ROW,
    Part::SEGMENT_GROUP,
    Part::GROUP_SEGMENT,
    Part::SEGMENT_RING,
    Part::HINT,
    Part::STRIP,
    Part::STRIP_SEGMENT,
    Part::STRIP_KEY,
    panels::ACTION_BAY,
    panels::ACTION_PAD,
    Part::CHIP,
    Part::LED,
    Part::READOUT,
];

/// How many parts the parts board mounts: catalog 0's before the generic
/// set, and the panels catalog's. The generic set (1.2 A4) has no
/// control and no shipped look yet, so the board, and the row it measures,
/// stay as they were; its parts join the board with their controls.
const BENCH_PART_COUNT: usize = 26;

/// `part`'s index in [`BENCH_PARTS`].
const fn bench_index(part: Part) -> usize {
    let mut i = 0;
    while i < BENCH_PART_COUNT {
        if BENCH_PARTS[i].is(part) {
            return i;
        }
        i += 1;
    }
    panic!("a part the parts board mounts")
}

#[allow(clippy::large_stack_arrays)]
static PARTS_SWITCH_RECIPES: [[Recipe; FINISHES]; BENCH_PART_COUNT] = {
    let mut out = [[*probe::FEEL.recipe(Part::KEY, Finish::Neutral); FINISHES]; BENCH_PART_COUNT];
    let mut p = 0;
    while p < BENCH_PART_COUNT {
        let part = BENCH_PARTS[p];
        let mut f = 0;
        while f < FINISHES {
            let mut r = *probe::FEEL.recipe(part, Finish::ALL[f]);
            match part.shape() {
                Shape::Ring => {
                    r.radius = Corners::all(5.0);
                    let mut s = 0;
                    while s < r.states.len() {
                        r.states[s].layers = ALT_OUTSIDE_RING;
                        s += 1;
                    }
                }
                Shape::FlushRing => {
                    r.radius = Corners::all(5.0);
                    let mut s = 0;
                    while s < r.states.len() {
                        r.states[s].layers = ALT_FLUSH_RING;
                        s += 1;
                    }
                }
                Shape::Box => {
                    r.radius = Corners::all(7.0);
                    r.border_w = 1.5;
                    if part.positioned() {
                        r.seam_w = 1.5;
                    }
                    r.states[State::Idle as usize].border = Token::AccentRing;
                }
            }
            out[p][f] = r;
            f += 1;
        }
        p += 1;
    }
    out
};

/// [`PARTS_SWITCH_RECIPES`]' row for `part`.
const fn bench_row(part: Part) -> PartRow {
    let i = bench_index(part);
    let r = &PARTS_SWITCH_RECIPES[i];
    PartRow::of([&r[0], &r[1], &r[2], &r[3], &r[4]])
}

/// The parts-switch feel's rows for the panels catalog.
static PARTS_SWITCH_PANELS_ROWS: [Option<PartRow>; 4] = [
    Some(bench_row(panels::HALF_ROW)),
    Some(bench_row(panels::CENTER_CELL)),
    Some(bench_row(panels::ACTION_BAY)),
    Some(bench_row(panels::ACTION_PAD)),
];

/// The parts-switch feel's look of the panels catalog.
static PARTS_SWITCH_PANELS: CatalogLook =
    CatalogLook::new(&panels::CATALOG, &PARTS_SWITCH_PANELS_ROWS);

static PARTS_SWITCH: Feel = {
    let mut feel = Feel::new(
        "bench parts switch",
        Kernel {
            key: bench_row(Part::KEY),
            focus_ring: bench_row(Part::FOCUS_RING),
            field_ring: bench_row(Part::FIELD_RING),
            base: bench_row(Part::BASE),
            sunken: bench_row(Part::SUNKEN),
            raised: bench_row(Part::RAISED),
            float: bench_row(Part::FLOAT),
        },
        probe::SCROLL_METRICS,
    );
    let mut p = 0;
    while p < BENCH_PART_COUNT {
        let part = BENCH_PARTS[p];
        if part.id().catalog().get() == CatalogId::WIDGETS.get() {
            feel = feel.row(part, bench_row(part));
        }
        p += 1;
    }
    feel.with_catalog(&PARTS_SWITCH_PANELS)
};

const _: () = assert!(PARTS_SWITCH.fits());

// `widgets/feel_switch_generic`: the generic set (1.2 A4) on a board of
// its own, all 10 parts on it from the first, so the 26-part row above
// keeps its count and a later control moves neither row's.

/// The generic set: the parts later controls draw.
static GENERIC_PARTS: [Part; GENERIC_PART_COUNT] = [
    Part::TRACK,
    Part::FILL,
    Part::THUMB,
    Part::CHECK,
    Part::RADIO,
    Part::MENU_ITEM,
    Part::POPOVER,
    Part::TOOLTIP,
    Part::NOTICE,
    Part::SKELETON,
];

/// How many parts the generic set holds.
const GENERIC_PART_COUNT: usize = 10;

/// The generic board's recipes: for each feel (0 installed, 1 the
/// switch's), part and finish, the probe's recipe of the part in its own
/// room. The switch's draws a wider radius and an `AccentRing` border, as
/// [`PARTS_SWITCH_RECIPES`] does for a box, in the same room.
#[allow(clippy::large_stack_arrays)]
static GENERIC_RECIPES: [[[Recipe; FINISHES]; GENERIC_PART_COUNT]; 2] = {
    let base = *probe::FEEL.recipe(Part::KEY, Finish::Neutral);
    let mut out = [[[base; FINISHES]; GENERIC_PART_COUNT]; 2];
    let mut p = 0;
    while p < GENERIC_PART_COUNT {
        let part = GENERIC_PARTS[p];
        let mut f = 0;
        while f < FINISHES {
            let mut r = *probe::FEEL.recipe(part, Finish::ALL[f]);
            r.layout = part.room();
            out[0][p][f] = r;
            r.radius = Corners::all(7.0);
            r.border_w = 1.5;
            r.states[State::Idle as usize].border = Token::AccentRing;
            out[1][p][f] = r;
            f += 1;
        }
        p += 1;
    }
    out
};

/// Feel `at`'s row of the generic set's part `p`.
const fn generic_row(at: usize, p: usize) -> PartRow {
    let r = &GENERIC_RECIPES[at][p];
    PartRow::of([&r[0], &r[1], &r[2], &r[3], &r[4]])
}

/// The probe's feel with a row of its own for every part of the generic
/// set: feel `at` of [`GENERIC_RECIPES`].
const fn generic_feel(name: &'static str, at: usize) -> Feel {
    let mut feel = probe::FEEL.derive(name);
    let mut p = 0;
    while p < GENERIC_PART_COUNT {
        feel = feel.row(GENERIC_PARTS[p], generic_row(at, p));
        p += 1;
    }
    feel
}

/// The generic board's installed feel, and the one it switches to.
static GENERIC_INSTALLED: Feel = generic_feel("bench generic", 0);
static GENERIC_SWITCH: Feel = generic_feel("bench generic switch", 1);

const _: () = assert!(GENERIC_INSTALLED.fits() && GENERIC_SWITCH.fits());

#[derive(Debug, Clone, Copy, PartialEq)]
struct PartBenchTile {
    part: Part,
    finish: Finish,
    position: Position,
    axis: Axis,
}

struct PartBenchTileBody;

impl Body for PartBenchTileBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let t = rd.widget::<PartBenchTile>();
        let recipe = t.look.recipe(rd, t.part, t.finish);
        let ring = t.part.ring().map(|r| t.look.recipe(rd, r, t.finish));
        let size = cx.size();
        let rect = [0.0, 0.0, size.width, size.height];
        let draw = if t.part.positioned() {
            PartDraw::new(recipe, State::Idle, rect)
                .run(t.position, t.axis)
                .ring(ring)
        } else {
            PartDraw::new(recipe, State::Idle, rect).ring(ring)
        };
        let _ = paint_part(cx, t.look, draw);
    }
}

impl Widget for PartBenchTile {
    type Body = PartBenchTileBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: Part::KEY.chassis().reserve,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 250)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> PartBenchTileBody {
        PartBenchTileBody
    }
}

#[derive(PartialEq)]
struct PartsBoard {
    tiles: Vec<PartBenchTile>,
}

impl Component for PartsBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(48.0, 24.0));
        ui.column().gap(2.0).show(|ui| {
            for (r, row) in self.tiles.chunks(16).enumerate() {
                ui.row().gap(2.0).key(r as u64).show(|ui| {
                    for (c, &tile) in row.iter().enumerate() {
                        ui.sized(fixed).key(c as u64).show(|ui| {
                            ui.add(tile);
                        });
                    }
                });
            }
        });
    }
}

/// `widgets/feel_switch_parts` (`MT-D6 §11` item 11): switches a scope holding
/// every [`Part`] of catalog 0 and the panels catalog (registered).
///
/// [`Self::generic`] is `widgets/feel_switch_generic`, the generic set's
/// board.
///
/// Mounts all 26 [`Part`]s across all 5 [`Finish`]es (plus all 4 [`Position`]s
/// × 2 [`Axis`]es on every positioned part = 235 tiles). Every switch frame
/// asserts zero Build/Measure/Place visits, exact Paint visits equal to the
/// tile count, and every tile segment written again.
pub struct FeelSwitchPartsLoad {
    /// The row's name, for the asserts.
    name: &'static str,
    phases: Phases,
    delta: FrameDelta,
    themes: Themes,
    other: FeelId,
    flipped: bool,
    tiles: usize,
}

impl FeelSwitchPartsLoad {
    /// Mount all 26 parts under `probe::THEME` and alternate against a feel
    /// with a distinct same-layout recipe for every `(Part, Finish)`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_feels(probe::THEME, &PARTS_SWITCH)
    }

    /// Mount all 26 parts under `theme` and alternate against `other_feel`
    /// (every `(Part, Finish)` must differ in recipe address and keep equal
    /// layouts).
    #[must_use]
    pub fn with_feels(theme: Theme, other_feel: &'static Feel) -> Self {
        Self::mount("feel_switch_parts", &theme, other_feel, &BENCH_PARTS)
    }

    /// `widgets/feel_switch_generic`: the 10 parts of the generic set in all
    /// 5 finishes (50 tiles), under the probe's theme with a row of its own
    /// for each, alternating against a feel with a distinct recipe for every
    /// `(Part, Finish)` in the same room.
    #[must_use]
    pub fn generic() -> Self {
        let theme = Theme::new(probe::SCHEME, probe::PALETTE, &GENERIC_INSTALLED);
        Self::mount(
            "feel_switch_generic",
            &theme,
            &GENERIC_SWITCH,
            &GENERIC_PARTS,
        )
    }

    /// Mount `parts` in every finish (and every position and axis of a
    /// positioned part) under `theme`, and alternate against `other_feel`.
    fn mount(name: &'static str, theme: &Theme, other_feel: &'static Feel, parts: &[Part]) -> Self {
        let mut tiles = Vec::with_capacity(235);
        for &part in parts {
            for finish in Finish::ALL {
                if part.positioned() {
                    for position in [
                        Position::Only,
                        Position::First,
                        Position::Middle,
                        Position::Last,
                    ] {
                        for axis in [Axis::Row, Axis::Column] {
                            tiles.push(PartBenchTile {
                                part,
                                finish,
                                position,
                                axis,
                            });
                        }
                    }
                } else {
                    tiles.push(PartBenchTile {
                        part,
                        finish,
                        position: Position::Only,
                        axis: Axis::Row,
                    });
                }
            }
        }
        let tile_count = tiles.len();
        let config = Config {
            nodes: 1_024,
            rows: 1_024,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(1_024, 1_024, 1.0);
        let (themes, other) = {
            let mut lease = unrooted.lease();
            let themes = theme.install_with(&mut lease, &[&panels::CATALOG]);
            let other = themes.add_feel(&mut lease, other_feel);
            (themes, other)
        };
        let mut phases = unrooted.root(themes.root(PartsBoard { tiles }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 512 << 10,
            segments: tile_count + 64,
            runs: tile_count * 2 + 128,
            edits: tile_count + 64,
            ids: tile_count + 64,
        });
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            name,
            phases,
            delta,
            themes,
            other,
            flipped: false,
            tiles: tile_count,
        }
    }

    /// Number of mounted part tiles (`235`: 115 unpositioned + 120
    /// positioned; `50` on the generic board).
    #[must_use]
    pub const fn tile_count(&self) -> usize {
        self.tiles
    }

    /// Flip the window's feel and step one frame, asserting exact Paint visits
    /// equal to [`Self::tile_count`] and zero Build/Measure/Place visits.
    ///
    /// # Panics
    ///
    /// When the switch fails, runs any lane other than Paint, or repaints a
    /// different tile count.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        let before = self.phases.visits();
        self.flipped = !self.flipped;
        let target = if self.flipped {
            self.other
        } else {
            FeelId::INSTALLED
        };
        let name = self.name;
        assert!(
            self.themes.set_feel(&mut self.phases.lease(), target),
            "each {name} frame flips feel"
        );
        self.phases.frame(false, &mut self.delta);
        let visits = self.phases.visits().since(before);
        let want = self.tiles as u64;
        assert_eq!(visits.lane(BUILD), 0, "{name} runs 0 Build");
        assert_eq!(visits.lane(MEASURE), 0, "{name} runs 0 Measure");
        assert_eq!(visits.lane(PLACE), 0, "{name} runs 0 Place");
        assert_eq!(
            visits.lane(PAINT),
            want,
            "{name} paints every mounted part tile"
        );
        assert_eq!(
            self.delta.segments().len(),
            self.tiles,
            "every mounted part tile emits updated records"
        );
        self.delta.reset();
        fold(visits)
    }

    /// Positive control (`MT-D6 §11` item 11): switching to the already-held
    /// feel returns `false`, visits 0 nodes in every lane, and writes 0
    /// segments.
    ///
    /// # Panics
    ///
    /// When a no-op switch reports a change or writes any segment.
    pub fn same_feel_frame(&mut self) -> Visits {
        let before = self.phases.visits();
        let current = if self.flipped {
            self.other
        } else {
            FeelId::INSTALLED
        };
        assert!(
            !self.themes.set_feel(&mut self.phases.lease(), current),
            "switching to the active feel is a no-op"
        );
        self.phases.frame(false, &mut self.delta);
        assert!(
            self.delta.segments().is_empty(),
            "same-feel switch writes 0 segments"
        );
        self.delta.reset();
        self.phases.visits().since(before)
    }
}

impl Default for FeelSwitchPartsLoad {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// `widgets/declared_part_paint_1k`: 1,000 bodies repainted by one cell flip,
// painting KEY, an app catalog's part the feel styles, or one it lends.
// ---------------------------------------------------------------------------

/// The bench's app catalog.
const BENCH_CATALOG: CatalogId = CatalogId::app(0);

/// The bench catalog's parts: a key the feel styles, and one it lends
/// (`KEY`'s row).
static BENCH_SPECS: [PartSpec; 2] = [
    PartSpec::new(5, &room::KEY)
        .interactive(Part::FOCUS_RING.id())
        .falls_back_to(Part::KEY.id())
        .named("BENCH_STYLED", PartId::of(BENCH_CATALOG, 0)),
    PartSpec::new(5, &room::KEY)
        .interactive(Part::FOCUS_RING.id())
        .falls_back_to(Part::KEY.id())
        .named("BENCH_LENT", PartId::of(BENCH_CATALOG, 1)),
];

/// The bench's app catalog (`0x40`).
static BENCH: Catalog = Catalog::new(BENCH_CATALOG, "bench", &[], &BENCH_SPECS);

/// The probe feel's look of the bench catalog: the styled part takes a key
/// recipe of its own (the probe key's, at its own address); the lent part
/// has no row.
static BENCH_STYLED_KEY: Recipe = *probe::FEEL.recipe(Part::KEY, Finish::Neutral);
static BENCH_ROWS: [Option<PartRow>; 1] = [Some(PartRow::all(&BENCH_STYLED_KEY))];
static BENCH_LOOK: CatalogLook = CatalogLook::new(&BENCH, &BENCH_ROWS);
static BENCH_FEEL: Feel = probe::FEEL
    .derive("bench declared")
    .with_catalog(&BENCH_LOOK);

/// Which part [`DeclaredPartPaintLoad`]'s bodies paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredArm {
    /// Catalog 0's [`Part::KEY`]: the baseline arm.
    Key,
    /// An app catalog's part the feel styles.
    Styled,
    /// An app catalog's part the feel does not style: `KEY`'s row, lent.
    Lent,
}

impl DeclaredArm {
    /// The part the arm paints.
    #[must_use]
    pub const fn part(self) -> Part {
        match self {
            Self::Key => Part::KEY,
            Self::Styled => Part::of(&BENCH_SPECS[0]),
            Self::Lent => Part::of(&BENCH_SPECS[1]),
        }
    }
}

kui_core::state! {
    /// [`DeclaredPartPaintLoad`]'s state.
    struct Lit {
        /// Read in Paint by every tile: its flip repaints them all.
        on: Local<bool>,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DeclaredTile {
    part: Part,
    lit: StateId<Lit>,
}

struct DeclaredTileBody;

impl Body for DeclaredTileBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let t = rd.widget::<DeclaredTile>();
        let on = *rd.local(&rd.state(t.lit).on);
        let recipe = t.look.recipe(rd, t.part, Finish::Neutral);
        let size = cx.size();
        let state = if on { State::Hover } else { State::Idle };
        let _ = paint_part(
            cx,
            t.look,
            PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]),
        );
    }
}

impl Widget for DeclaredTile {
    type Body = DeclaredTileBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: self.part.chassis().reserve,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 251)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> DeclaredTileBody {
        DeclaredTileBody
    }
}

#[derive(PartialEq)]
struct DeclaredBoard {
    part: Part,
    lit: StateId<Lit>,
}

impl Component for DeclaredBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(48.0, 32.0));
        let tile = DeclaredTile {
            part: self.part,
            lit: self.lit,
        };
        ui.column().gap(2.0).show(|ui| {
            for r in 0..KEYS / ROW {
                ui.row().gap(2.0).key(r as u64).show(|ui| {
                    for c in 0..ROW {
                        ui.sized(fixed).key(c as u64).show(|ui| {
                            ui.add(tile);
                        });
                    }
                });
            }
        });
    }
}

/// `widgets/declared_part_paint_1k`: [`KEYS`] tiles painting one part,
/// all repainted by one cell flip per frame (idle and hover alternate).
///
/// The arms paint [`Part::KEY`], an app catalog's part the feel styles,
/// or one it lends `KEY`'s row to ([`DeclaredArm`]): a part read is the
/// same loads for each (its catalog's cell slice, a bounds check, the
/// cell), so the styled and lent arms stay within the noise of the KEY
/// arm. The bench catalog is registered with the window.
pub struct DeclaredPartPaintLoad {
    phases: Phases,
    delta: FrameDelta,
    lit: StateId<Lit>,
    on: bool,
}

impl DeclaredPartPaintLoad {
    /// The board painting `arm`'s part, past its first frame.
    ///
    /// # Panics
    ///
    /// When the first frame did not paint every tile.
    #[must_use]
    pub fn new(arm: DeclaredArm) -> Self {
        let config = Config {
            nodes: KEYS * 2 + 256,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let (themes, lit) = {
            let mut lease = unrooted.lease();
            let theme = Theme::new(probe::SCHEME, probe::PALETTE, &BENCH_FEEL);
            let themes = theme.install_with(&mut lease, &[&BENCH]);
            let lit = lease.insert_state(|cx| Lit {
                on: cx.local(false),
            });
            (themes, lit)
        };
        let mut phases = unrooted.root(themes.root(DeclaredBoard {
            part: arm.part(),
            lit,
        }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 512 << 10,
            segments: KEYS + 64,
            runs: KEYS * 2 + 128,
            edits: KEYS + 64,
            ids: KEYS + 64,
        });
        let first = run(&mut phases, &mut delta);
        assert!(first.lane(PAINT) >= KEYS as u64, "every tile painted");
        delta.reset();
        Self {
            phases,
            delta,
            lit,
            on: false,
        }
    }

    /// One frame: the cell flips and every tile repaints in its new state.
    ///
    /// # Panics
    ///
    /// When a lane other than Paint ran, or a tile did not repaint.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.on = !self.on;
        let on = self.on;
        self.phases
            .lease()
            .update(self.lit, |lit, marks| lit.on.set(marks, on));
        let visits = run(&mut self.phases, &mut self.delta);
        assert_eq!(visits.lane(BUILD), 0, "declared_part_paint runs 0 Build");
        assert_eq!(
            visits.lane(MEASURE),
            0,
            "declared_part_paint runs 0 Measure"
        );
        assert_eq!(visits.lane(PLACE), 0, "declared_part_paint runs 0 Place");
        assert_eq!(
            visits.lane(PAINT),
            KEYS as u64,
            "declared_part_paint repaints every tile"
        );
        self.delta.reset();
        fold(visits)
    }
}

// ---------------------------------------------------------------------------
// `widgets/colour_paint_1k`, `widgets/colour_base_paint_1k` and
// `widgets/colour_token_paint_1k`: 1,000 tiles repainted by one cell flip,
// painting catalog colours (or, for comparison, tokens).
// ---------------------------------------------------------------------------

/// [`CHART_SHAPE`]'s eight series.
const CHART_SERIES: [Colour; 8] = [
    CHART_SHAPE.colour(0),
    CHART_SHAPE.colour(1),
    CHART_SHAPE.colour(2),
    CHART_SHAPE.colour(3),
    CHART_SHAPE.colour(4),
    CHART_SHAPE.colour(5),
    CHART_SHAPE.colour(6),
    CHART_SHAPE.colour(7),
];

/// What a [`ColourPaintLoad`]'s tiles paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColourArm {
    /// `widgets/colour_paint_1k`: one catalog colour, read with
    /// [`crate::Look::colour`].
    One,
    /// `widgets/colour_base_paint_1k`: eight, through one
    /// [`crate::Look::colours`].
    Eight,
    /// `widgets/colour_token_paint_1k`: the same tile as [`Self::One`]
    /// painting a token with [`crate::Look::paint`] (no state read), for
    /// comparison.
    Token,
}

impl ColourArm {
    /// The rects each tile fills.
    const fn quads(self) -> u32 {
        match self {
            Self::One | Self::Token => 1,
            Self::Eight => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ColourTile {
    arm: ColourArm,
    lit: StateId<Lit>,
}

struct ColourTileBody;

impl Body for ColourTileBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let t = rd.widget::<ColourTile>();
        let on = usize::from(*rd.local(&rd.state(t.lit).on));
        let size = cx.size();
        match t.arm {
            ColourArm::One => {
                let paint = t.look.colour(rd, CHART_SERIES[on]);
                cx.fill_rect([0.0, 0.0, size.width, size.height], paint);
            }
            ColourArm::Token => {
                let paint = t.look.paint([Token::Accent, Token::Warning][on]);
                cx.fill_rect([0.0, 0.0, size.width, size.height], paint);
            }
            ColourArm::Eight => {
                let base = t.look.colours(rd, CHART_SHAPE.id());
                let step = size.width / 8.0;
                for (k, x) in (0..8_u8).map(|k| (usize::from(k), f32::from(k) * step)) {
                    let paint = base.paint(CHART_SERIES[(k + on) % 8]);
                    cx.fill_rect([x, 0.0, x + step, size.height], paint);
                }
            }
        }
    }
}

impl Widget for ColourTile {
    type Body = ColourTileBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, self.arm.quads()),
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 250)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> ColourTileBody {
        ColourTileBody
    }
}

#[derive(PartialEq)]
struct ColourBoard {
    arm: ColourArm,
    lit: StateId<Lit>,
}

impl Component for ColourBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(48.0, 32.0));
        let tile = ColourTile {
            arm: self.arm,
            lit: self.lit,
        };
        ui.column().gap(2.0).show(|ui| {
            for r in 0..KEYS / ROW {
                ui.row().gap(2.0).key(r as u64).show(|ui| {
                    for c in 0..ROW {
                        ui.sized(fixed).key(c as u64).show(|ui| {
                            ui.add(tile);
                        });
                    }
                });
            }
        });
    }
}

/// `widgets/colour_paint_1k`, `widgets/colour_base_paint_1k` and
/// `widgets/colour_token_paint_1k`: [`KEYS`] tiles painting catalog colours.
///
/// The tiles paint [`CHART_SHAPE`]'s colours (or the tokens its first two
/// series fall back to), all repainted by one cell flip per frame (the
/// series shift by one).
///
/// A colour read is one state lookup with no edge and an add
/// ([`crate::Look::colour`]): `colour_paint_1k` less
/// `colour_token_paint_1k`, the same tile painting a token
/// ([`crate::Look::paint`]), is what a colour read costs over a token
/// read. The eight-colour arm
/// takes one [`crate::Look::colours`] for its eight paints. The catalog is
/// registered with the window.
pub struct ColourPaintLoad {
    phases: Phases,
    delta: FrameDelta,
    lit: StateId<Lit>,
    on: bool,
}

impl ColourPaintLoad {
    /// The board painting `arm`'s colours, past its first frame.
    ///
    /// # Panics
    ///
    /// When the first frame did not paint every tile.
    #[must_use]
    pub fn new(arm: ColourArm) -> Self {
        let config = Config {
            nodes: KEYS * 2 + 256,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let (themes, lit) = {
            let mut lease = unrooted.lease();
            let themes = probe::THEME.install_with(&mut lease, &[&CHART_SHAPE]);
            let lit = lease.insert_state(|cx| Lit {
                on: cx.local(false),
            });
            (themes, lit)
        };
        let mut phases = unrooted.root(themes.root(ColourBoard { arm, lit }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 512 << 10,
            segments: KEYS + 64,
            runs: KEYS * 2 + 128,
            edits: KEYS + 64,
            ids: KEYS + 64,
        });
        let first = run(&mut phases, &mut delta);
        assert!(first.lane(PAINT) >= KEYS as u64, "every tile painted");
        delta.reset();
        Self {
            phases,
            delta,
            lit,
            on: false,
        }
    }

    /// One frame: the cell flips and every tile repaints in the next
    /// series.
    ///
    /// # Panics
    ///
    /// When a lane other than Paint ran, a tile did not repaint, or one
    /// wrote no other records.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.on = !self.on;
        let on = self.on;
        self.phases
            .lease()
            .update(self.lit, |lit, marks| lit.on.set(marks, on));
        let visits = run(&mut self.phases, &mut self.delta);
        assert_eq!(
            visits.lane(PAINT),
            KEYS as u64,
            "colour_paint repaints every tile"
        );
        assert_eq!(visits.nodes_visited(), KEYS as u64, "no other lane runs");
        assert_eq!(
            self.delta.segments().len(),
            KEYS,
            "each repaint writes other records"
        );
        assert!(self.delta.palette_writes().is_empty(), "no palette write");
        self.delta.reset();
        fold(visits)
    }
}

/// Number fields on a [`RoomPaintLoad`]'s board, each with steppers.
pub const ROOM_NUMS: usize = 160;
/// Strips on a [`RoomPaintLoad`]'s board, each windowed with page keys.
pub const ROOM_STRIPS: usize = 40;
/// Hints on a [`RoomPaintLoad`]'s board.
pub const ROOM_HINTS: usize = 160;
/// A [`RoomPaintLoad`] board's widgets in a row.
const ROOM_ROW: usize = 8;
/// The nodes each [`RoomPaintLoad`] frame repaints, pinned: the 160 number
/// fields (one node each, its well and steppers drawn by its body), the
/// 160 hints, and five nodes for each of the 40 strips (the strip, the two
/// presets it shows and its two page keys; a strip that stopped windowing
/// would repaint nine). A body that stopped repainting changes it too and
/// stops the run.
const ROOM_PAINTS: u64 = 520;
/// The nodes each [`RoomPaintLoad`] frame runs `Props` on, pinned: none.
const ROOM_PROPS: u64 = 0;
/// The segments each [`RoomPaintLoad`] frame writes again, pinned: one
/// per repainted node.
const ROOM_SEGMENTS: usize = 520;

/// A strip's presets: more than fit its width, so it shows page keys.
const ROOM_DATES: [&str; 8] = [
    "JAN 17", "JAN 24", "JAN 31", "FEB 07", "FEB 14", "FEB 21", "FEB 28", "MAR 07",
];

/// [`RoomPaintLoad`]'s board: number fields with steppers, windowed strips
/// and hints, each in rows of [`ROOM_ROW`].
#[derive(PartialEq)]
struct RoomBoard {
    nums: Vec<StateId<crate::NumFieldState>>,
    strips: Vec<StateId<crate::SegmentedState>>,
    numeric: StyleId,
    text: StyleId,
    small: StyleId,
}

impl Component for RoomBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        let segs: [crate::Seg<crate::Text>; 8] = ROOM_DATES.map(crate::Seg::new);
        let strip_box = SizedBox::new(Size::ZERO, Size::new(240.0, f32::INFINITY));
        ui.column().gap(4.0).show(|ui| {
            for (r, row) in self.nums.chunks(ROOM_ROW).enumerate() {
                ui.row().gap(4.0).key(r as u64).show(|ui| {
                    for (c, &num) in row.iter().enumerate() {
                        ui.add(
                            crate::NumField::new(num, self.numeric)
                                .stepper(true)
                                .key(c as u64),
                        );
                    }
                });
            }
            for (r, row) in self.strips.chunks(ROOM_ROW / 2).enumerate() {
                ui.row().gap(4.0).key((1_000 + r) as u64).show(|ui| {
                    for (c, &strip) in row.iter().enumerate() {
                        ui.sized(strip_box).key(c as u64).show(|ui| {
                            ui.add(
                                crate::Segmented::momentary_of(strip, &segs, self.text)
                                    .variant(crate::Variant::Strip),
                            );
                        });
                    }
                });
            }
            for r in 0..ROOM_HINTS / (ROOM_ROW * 4) {
                ui.row().gap(4.0).key((2_000 + r) as u64).show(|ui| {
                    for c in 0..ROOM_ROW * 4 {
                        ui.add(crate::Hint::text("Q", self.small).key(c as u64));
                    }
                });
            }
        });
    }
}

/// `widgets/room_paint_switch`: a board of bodies that read their rooms in
/// Paint, switching feel on alternate frames.
///
/// [`ROOM_NUMS`] number fields with steppers, [`ROOM_STRIPS`] strips
/// windowed with page keys and [`ROOM_HINTS`] hints switch between the
/// probe feel and one with another recipe for every part in the same room
/// (the parts switch's).
///
/// Every body here reads its part's room from the look in Paint as well as
/// Measure (ADR-055, decision 12), so the row gates that read on the bodies
/// that make it: the number field (its well's and steppers' rooms), the
/// strip's page keys and the hint. The rooms do not change, so no lane but
/// Paint runs; each frame repaints `ROOM_PAINTS` nodes and writes
/// `ROOM_SEGMENTS` segments again (asserted, exactly).
pub struct RoomPaintLoad {
    phases: Phases,
    delta: FrameDelta,
    themes: Themes,
    other: FeelId,
    flipped: bool,
}

impl RoomPaintLoad {
    /// The board on the neutral `probe` theme, its text shaped from
    /// `fonts`, past its first frame.
    ///
    /// # Panics
    ///
    /// When the first frame did not paint every widget.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
        let mut declared = DeclaredStyles::new();
        let numeric = declared.declare(
            &TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let text = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let small = declared.declare(&TextStyle::default().font_size(11.0).single_line());
        let config = Config {
            nodes: 4_096,
            rows: 2_048,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 1.0);
        let (themes, other, board) = {
            let mut lease = unrooted.lease();
            let themes = probe::THEME.install_with(&mut lease, &[&panels::CATALOG]);
            let other = themes.add_feel(&mut lease, &PARTS_SWITCH);
            let nums = (0..ROOM_NUMS)
                .map(|i| {
                    lease.insert_state(|cx| {
                        crate::NumFieldState::new(
                            cx,
                            kui_core::numeric::Fixed::new(100 + i as i64, 2),
                        )
                    })
                })
                .collect();
            let strips = (0..ROOM_STRIPS)
                .map(|_| lease.insert_state(crate::SegmentedState::new))
                .collect();
            let board = RoomBoard {
                nums,
                strips,
                numeric,
                text,
                small,
            };
            (themes, other, board)
        };
        let mut phases = unrooted.root(themes.root(board));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 1 << 20,
            segments: 2_048,
            runs: 4_096,
            edits: 2_048,
            ids: 4_096,
        });
        let first = run(&mut phases, &mut delta);
        assert!(
            first.lane(PAINT) >= (ROOM_NUMS + ROOM_STRIPS + ROOM_HINTS) as u64,
            "the board painted"
        );
        delta.reset();
        Self {
            phases,
            delta,
            themes,
            other,
            flipped: false,
        }
    }

    /// Flip the feel and run the frame: what it visited.
    fn switch(&mut self) -> Visits {
        self.flipped = !self.flipped;
        let target = if self.flipped {
            self.other
        } else {
            FeelId::INSTALLED
        };
        assert!(
            self.themes.set_feel(&mut self.phases.lease(), target),
            "each room_paint frame flips feel"
        );
        let visits = run(&mut self.phases, &mut self.delta);
        assert_eq!(visits.lane(BUILD), 0, "room_paint runs 0 Build");
        assert_eq!(visits.lane(MEASURE), 0, "room_paint runs 0 Measure");
        assert_eq!(visits.lane(PLACE), 0, "room_paint runs 0 Place");
        assert_eq!(
            (
                visits.lane(PROPS),
                visits.lane(PAINT),
                self.delta.segments().len()
            ),
            (ROOM_PROPS, ROOM_PAINTS, ROOM_SEGMENTS),
            "room_paint's Props runs, repaints and segments written again"
        );
        self.delta.reset();
        visits
    }

    /// One frame: the feel flips and the board repaints.
    ///
    /// # Panics
    ///
    /// When Build, Measure or Place ran, or Props, Paint or the written
    /// segments differ from their pinned counts.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        fold(self.switch())
    }
}

/// [`IconPaintLoad`]'s icons.
pub const ICONS: usize = 1_000;

kui_core::state! {
    /// [`IconPaintLoad`]'s state.
    struct Shown {
        /// Read in Paint by every icon: its flip draws them all again.
        icon: Local<IconId>,
    }
}

/// [`IconPaintLoad`]'s board: 25 rows of 40 icons, bound to one cell, in
/// the five sizes by turns.
#[derive(PartialEq)]
struct IconBoard(StateId<Shown>);

impl Component for IconBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        let icon = Shown::icon(self.0);
        ui.column().gap(2.0).show(|ui| {
            for row in 0..ICONS / ROW {
                ui.row().gap(2.0).key(row as u64).show(|ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let size = IconSize::ALL[i % IconSize::ALL.len()];
                        ui.add(Icon::new(icon).size(size).key(i as u64));
                    }
                });
            }
        });
    }
}

/// `widgets/icon_paint_1k`'s window and frame.
///
/// [`ICONS`] icon widgets at 2x on the neutral `probe` theme, bound to one
/// cell. Each frame flips the cell to the set's other icon: every icon's
/// Paint runs and is written (one glyph), and no other lane runs (asserted,
/// exactly).
pub struct IconPaintLoad {
    phases: Phases,
    delta: FrameDelta,
    shown: StateId<Shown>,
    set: CatalogId,
    flipped: bool,
}

impl IconPaintLoad {
    /// The board, drawing the first two icons of set `set`, which `fonts`
    /// holds, past its first frame.
    ///
    /// # Panics
    ///
    /// When the first frame did not paint every icon, each as one glyph.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>, set: CatalogId) -> Self {
        let config = Config {
            nodes: 2_048,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, DeclaredStyles::new()));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, 2.0);
        let (themes, shown) = {
            let mut lease = unrooted.lease();
            let themes = probe::THEME.install(&mut lease);
            let first = IconId { set, index: 0 };
            let shown = lease.insert_state(|cx| Shown {
                icon: cx.local(first),
            });
            (themes, shown)
        };
        let mut phases = unrooted.root(themes.root(IconBoard(shown)));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 1 << 20,
            segments: 2_048,
            runs: 2_048,
            edits: 2_048,
            ids: 2_048,
        });
        let first = run(&mut phases, &mut delta);
        assert!(first.lane(PAINT) >= ICONS as u64, "the board painted");
        let glyphs: usize = (delta.segments().iter())
            .flat_map(|segment| delta.runs_of(segment))
            .filter_map(|run| delta.run_records::<GlyphRec>(run))
            .map(<[GlyphRec]>::len)
            .sum();
        assert_eq!(glyphs, ICONS, "each icon is one glyph");
        delta.reset();
        Self {
            phases,
            delta,
            shown,
            set,
            flipped: false,
        }
    }

    /// One frame: the cell flips to the other icon and every icon draws it.
    ///
    /// # Panics
    ///
    /// When a lane but Paint ran, or Paint or the written segments differ
    /// from [`ICONS`].
    #[inline]
    pub fn frame(&mut self) -> u64 {
        self.flipped = !self.flipped;
        let icon = IconId {
            set: self.set,
            index: u16::from(self.flipped),
        };
        let shown = self.shown;
        self.phases
            .lease()
            .update(shown, |state, marks| state.icon.set(marks, icon));
        let visits = run(&mut self.phases, &mut self.delta);
        assert_eq!(
            [BUILD, MEASURE, PLACE, PROPS].map(|lane| visits.lane(lane)),
            [0; 4],
            "icon_paint runs Paint alone"
        );
        assert_eq!(
            (visits.lane(PAINT), self.delta.segments().len()),
            (ICONS as u64, ICONS),
            "icon_paint draws and writes every icon again"
        );
        self.delta.reset();
        fold(visits)
    }
}

/// The buttons on an [`AppRootInputLoad`]'s page, in rows of `INPUT_ROW`.
pub const INPUT_BUTTONS: usize = 40;
/// The buttons in a row of an [`AppRootInputLoad`]'s page.
const INPUT_ROW: usize = 8;
/// The time between an [`AppRootInputLoad`]'s frames.
const INPUT_FRAME: Duration = Duration::from_micros(8_333);

kui_core::state! {
    /// [`AppRootInputLoad`]'s state.
    struct InputPage {
        /// What the buttons' action counts: one a press and release.
        clicks: Local<u64>,
    }
}

/// [`AppRootInputLoad`]'s buttons' action.
fn input_click(page: &mut InputPage, marks: &mut Marks) {
    page.clicks.edit(marks, |n| *n = n.wrapping_add(1));
}

/// [`AppRootInputLoad`]'s view: labelled buttons in rows, and no tip.
#[derive(PartialEq)]
struct InputButtons {
    st: StateId<InputPage>,
    style: StyleId,
}

impl Component for InputButtons {
    fn view(&self, ui: &mut Ui<'_>) {
        let on_click = Action::on(self.st, input_click);
        ui.column().gap(4.0).show(|ui| {
            for row in 0..INPUT_BUTTONS / INPUT_ROW {
                ui.row().gap(4.0).key(row as u64).show(|ui| {
                    for i in row * INPUT_ROW..(row + 1) * INPUT_ROW {
                        let button = Button::labeled(REBIND_LABEL, self.style, on_click);
                        ui.add(button.key(i as u64));
                    }
                });
            }
        });
    }
}

/// What an [`AppRootInputLoad`] frame sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputStep {
    /// The pointer moves onto the next button.
    Move,
    /// A primary press on it.
    Down,
    /// Its release: a click.
    Up,
    /// A mouse wheel's notch over it (no phase: each one is hit-tested
    /// and delivered), which nothing on the page takes.
    Wheel,
}

/// `widgets/app_root_input`: an app window's input, one a frame.
///
/// An [`crate::AppRoot`] window, as every `kui::App` window is, with
/// [`INPUT_BUTTONS`] buttons and no tip. Each frame sends one input and
/// runs the frame it asks for, in turn: the pointer moves onto the next
/// button, presses it, releases it, scrolls over it.
///
/// The window's tooltip host keeps the window's cold side, so its presses
/// and wheels also write their times there (`Lease::last_input`) and its
/// dispatch takes the branches of a window with pop-ups. The row times the
/// whole input path of an app window with no tip, hover, press, click and
/// an unhandled wheel with their frames: a change to those branches moves
/// it. Each frame asserts its input's mark: the pointer on the button, the
/// press's time written, the click counted, and the wheel hit-tested (a
/// wheel the core drops tests nothing) with its time written and nothing
/// run.
pub struct AppRootInputLoad {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    now: Instant,
    st: StateId<InputPage>,
    /// The buttons, and the middle of each in the window.
    buttons: Vec<NodeId>,
    middles: Vec<Point>,
    /// The frames sent: the step is the count's rest by four, the button
    /// its quotient's by the count of buttons.
    sent: usize,
    /// The hit tests the last frame's dispatch ran: a wheel the core
    /// dropped runs none.
    dispatch_hits: u64,
}

impl AppRootInputLoad {
    /// The page on the neutral `probe` theme, its labels shaped from
    /// `fonts`, come to rest.
    ///
    /// # Panics
    ///
    /// When the page does not come to rest or shows other than
    /// [`INPUT_BUTTONS`] buttons.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).max_lines(1));
        let config = Config {
            nodes: 256,
            rows: 512,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(800, 600, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| InputPage {
                clicks: cx.local(0),
            });
            (themes, st)
        };
        let phases = unrooted.root(crate::AppRoot::new(themes, InputButtons { st, style }));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            pending: Pending::new(),
            now: Instant::now(),
            st,
            buttons: Vec::new(),
            middles: Vec::new(),
            sent: 0,
            dispatch_hits: 0,
        };
        load.settle();
        let root = load.phases.root();
        let buttons: Vec<NodeId> = (load.phases.nodes().preorder(root))
            .expect("mounted")
            .filter(|&node| {
                (load.phases.nodes().node(node)).is_some_and(|n| n.kind() == crate::kinds::BUTTON)
            })
            .collect();
        assert_eq!(buttons.len(), INPUT_BUTTONS, "the page's buttons");
        load.middles = buttons
            .iter()
            .map(|&node| {
                let [x, y, w, h] = load.phases.abs_rect(node).expect("laid out");
                Point::new(x + w / 2.0, y + h / 2.0)
            })
            .collect();
        load.buttons = buttons;
        load
    }

    /// One dispatch at the next sample, then the frame and its re-test;
    /// the frame's visits.
    fn run(&mut self) -> Visits {
        self.now += INPUT_FRAME;
        let hits = self.phases.visits().hit_tests();
        self.phases.dispatch(&mut self.pending, self.now);
        self.dispatch_hits = self.phases.visits().hit_tests() - hits;
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        self.phases.rehover(self.now);
        visits
    }

    /// Frames until one does nothing.
    fn settle(&mut self) {
        for _ in 0..64 {
            let v = self.run();
            if v.nodes_visited() == 0 && self.delta.rows().is_empty() {
                return;
            }
        }
        panic!("the page did not come to rest");
    }

    fn clicks(&mut self) -> u64 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("its state").clicks.get(&lease)
    }

    /// One timed frame: the next input and the frame it asks for; checked.
    ///
    /// # Panics
    ///
    /// When the frame did not do its input's work.
    pub fn frame(&mut self) -> Visits {
        let step = [
            InputStep::Move,
            InputStep::Down,
            InputStep::Up,
            InputStep::Wheel,
        ][self.sent % 4];
        let index = (self.sent / 4) % INPUT_BUTTONS;
        let (at, target) = (self.middles[index], self.buttons[index]);
        self.sent += 1;
        let stamp = Stamp::at(self.now + INPUT_FRAME);
        let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
        let clicks = if step == InputStep::Up {
            self.clicks()
        } else {
            0
        };
        self.pending.push(match step {
            InputStep::Move => Input::Move { at, stamp },
            InputStep::Down => Input::Down {
                button,
                at,
                modifiers,
                stamp,
            },
            InputStep::Up => Input::Up {
                button,
                at,
                modifiers,
                stamp,
            },
            InputStep::Wheel => Input::Wheel {
                delta: Point::new(0.0, -4.0),
                phase: WheelPhase::None,
                stamp,
            },
        });
        let v = self.run();
        let input = self.phases.lease().last_input();
        match step {
            InputStep::Move => assert!(
                self.phases.hovered().any(|node| node == target),
                "the pointer is on the button"
            ),
            InputStep::Down => assert_eq!(input.press, Some(self.now), "the press's time written"),
            InputStep::Up => assert_eq!(self.clicks(), clicks + 1, "one click"),
            InputStep::Wheel => {
                assert!(
                    self.dispatch_hits > 0,
                    "the wheel hit-tested, so delivered: a wheel the core drops tests nothing"
                );
                assert_eq!(input.wheel, Some(self.now), "the wheel's time written");
                assert_eq!(v.nodes_visited(), 0, "a wheel nothing takes runs nothing");
            }
        }
        v
    }
}
