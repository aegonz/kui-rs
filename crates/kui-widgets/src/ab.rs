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

use kui_core::cells::Local;
use kui_core::layout::Flex;
use kui_core::node::{MountSpec, NodeKind, SegmentSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{Body, Config, PAINT, PaintCx, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, PaletteEntry};

use crate::feel::{Feel, Finish, Part, Recipe};
use crate::look::{Theme, WidgetProps};
use crate::probe;
use crate::theme::{ACCENT_TOKENS, CHROME_TOKENS, ChromeBlock, Scheme, Srgb, Token};
use crate::themes::{FeelId, SchemeId, Themes};
use crate::{Button, Component, Root, Ui, Widget};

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
    radius: CornerRadii::all(6.0),
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
/// Probe Primary key with squarer corners.
static SWITCH_DOME: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*probe::FEEL.recipe(Part::Key, Finish::Primary)
};
/// Probe focus ring with squarer corners.
static SWITCH_RING: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*probe::FEEL.recipe(Part::FocusRing, Finish::Neutral)
};
/// Probe feel with another recipe in every part and finish, each in the same
/// layout: a switch to it repaints every key and measures none.
static SWITCH: Feel = probe::FEEL
    .derive("bench switch")
    .part(Part::Key, &SWITCH_KEY)
    .with(Part::Key, Finish::Primary, &SWITCH_DOME)
    .part(Part::FocusRing, &SWITCH_RING);
/// Probe feel with its Primary key alone overridden.
static OVERRIDE: Feel =
    probe::FEEL
        .derive("bench override")
        .with(Part::Key, Finish::Primary, &SWITCH_DOME);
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
    /// palette publishes both ambient blocks.
    Scheme,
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
    /// Whether the window holds the other feel or scheme.
    flipped: bool,
    /// The background's entry the last scheme frame published.
    bg: PaletteEntry,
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
        let config = Config {
            nodes: 2 * KEYS,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(width, height, scale);
        let (themes, feel, scheme) = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let feel = themes.add_feel(&mut lease, other_feel);
            let scheme = themes.add_scheme(&mut lease, other_scheme);
            (themes, feel, scheme)
        };
        let phases = unrooted.root(themes.root(Board));
        let mut load = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            themes,
            step,
            feel,
            scheme,
            flipped: false,
            bg: PaletteEntry { rgba: [0.0; 4] },
        };
        let first = run(&mut load.phases, &mut load.delta);
        // Every key declares a segment and paints on the first frame. The
        // measured frames' counts are exact.
        assert!(first.lane(PAINT) >= KEYS as u64, "the board painted");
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
        check(self.step, &mut self.bg, visits, &self.delta);
        self.delta.reset();
        fold(visits)
    }

    /// The window's FULL replay: what the renderer's first frame draws.
    pub fn replay(&self, delta: &mut FrameDelta) {
        self.phases.replay(delta);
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
        check(self.step, &mut self.bg, visits, delta);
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
/// delta it recorded; `bg` is the background the last scheme frame
/// published.
fn check(step: ThemeStep, bg: &mut PaletteEntry, visits: Visits, delta: &FrameDelta) {
    let painted = match step {
        ThemeStep::Feel => KEYS,
        ThemeStep::Override => PRIMARY_KEYS,
        ThemeStep::Scheme => 0,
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
    if step == ThemeStep::Scheme {
        assert_eq!(writes.len(), 1, "one palette range");
        let write = &writes[0];
        assert_eq!(
            (write.first, write.count as usize),
            (
                u32::from(ChromeBlock::AMBIENT.base()),
                CHROME_TOKENS + ACCENT_TOKENS
            ),
            "both ambient blocks"
        );
        let entry = delta.palette_entries(write)[Token::Bg as usize];
        assert_ne!(entry, *bg, "the published range differs");
        *bg = entry;
    } else {
        assert!(writes.is_empty(), "a feel switch writes no palette");
    }
}

/// The board: [`KEYS`] keys in 25 rows of 40, about 1,356 by 846
/// points: inside the render scene's target (1,512 by 982) and the
/// 2,048-pixel square.
#[derive(PartialEq)]
struct Board;

impl Component for Board {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(4.0), |ui| {
            for row in 0..KEYS / ROW {
                ui.key(row as u64).row(Flex::row().gap(4.0), |ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let finish = if i % PRIMARY_EVERY == 0 {
                            Finish::Primary
                        } else {
                            Finish::Neutral
                        };
                        ui.key(i as u64).add(Button::new(()).finish(finish));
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
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        rd.local(&rd.state(self.0).tick);
        for key in 0..LEAVES as u64 {
            ui.key(key).add(Leaf(key));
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

/// What a frame visited, folded into one word for `black_box`.
fn fold(visits: Visits) -> u64 {
    visits.total() + (visits.compares() << 20) + (visits.skips() << 40)
}
