//! The tile frame end to end, headless: a tier change measures the content
//! once, at its real size, before anything paints (and the bar's two
//! controls, a tier cell and a measure before the ask, fail it); ADR-027's
//! 520-point switch in one frame; a resize that keeps the tier builds
//! nothing; the frame's box, not the content's, picks the tier;
//! device-pixel tiers follow the scale, even with the box unchanged; a dry
//! query and a refused ask; a feel with another inset moves the boxes, one
//! with the same inset writes no row; Fit and Clip constraints and the
//! clip row; a Fit content that fits counting no overflow; a frame with
//! no inner area hides its content; a tile's scroll handing the wheel to
//! the page at its end; hysteresis kept in the frame;
//! Props that write only what changed; a warm resize of 64 frames
//! allocating nothing; the grip; and inert handles.

use std::cell::{Cell, RefCell};
use std::thread::LocalKey;
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{CursorIcon, Input, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Constraints, Size, SizedBox, snap};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind};
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, MEASURE, MeasureCx, PAINT, PROPS, Phases, Rd, StateId, lane,
};
use kui_core::visits::{OverflowSite, Visits};
use kui_counters::alloc::{Counting, Snapshot};
use kui_dashboard::{
    Breakpoint, Breakpoints, Compact, DashState, Dashboard, GridBody, GridSpec, GripBody,
    HandleBody, Handles, Overflow, Rect, Sizing, Tier, TierAxis, Tiers, TileAt, TileFrameBody,
    TileId, TileKind, Tiles,
};
use kui_records::{DeltaCapacity, FrameDelta, RowIndex, RowKind};
use kui_widgets::feel::{FINISHES, PARTS, STATES, StateLook};
use kui_widgets::probe::{FEEL, THEME};
use kui_widgets::{
    Component, Feel, Finish, Look, Part, Recipe, ScrollAxes, ScrollState, Themes, Token, Ui,
    Widget, WidgetProps, chassis_inset,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 1_024,
    edits: 256,
    ids: 512,
};

/// ADR-027's query: one threshold at 520 points wide.
const AT_520: Tiers = Tiers::points(TierAxis::Width, &[520.0], 0.0);

/// A 6×3 tile with ADR-027's tiers.
const WIDE: TileKind = TileKind(0);
/// A 3×2 tile with a 24-point header.
const HEADED: TileKind = TileKind(1);
/// A 3×2 tile whose content is clipped.
const CLIPPED: TileKind = TileKind(2);
/// A 4×2 tile whose 1000-point content scrolls.
const LIST: TileKind = TileKind(3);
/// A 6×3 tile with one threshold at 1000 device pixels wide.
const PIXELS: TileKind = TileKind(4);
/// A 6×3 tile with ADR-027's threshold and 40 points of hysteresis.
const STICKY: TileKind = TileKind(5);
/// A 3×2 tile with no handles.
const BARE: TileKind = TileKind(6);
/// A 4×2 tile with a 24-point header whose content scrolls, with one
/// threshold at 300 points wide.
const FEED: TileKind = TileKind(7);
/// A 6×3 tile with one threshold at 900 device pixels wide.
const SCALED: TileKind = TileKind(8);
/// A 3×2 tile whose `Fit` content is an inflexible row far wider than it.
const OVER: TileKind = TileKind(9);

/// The probe's Raised recipe with a 3-point rim: an inset of 6 points
/// where the probe's is 5.
static THICK_RAISED: Recipe = Recipe {
    border_w: 3.0,
    ..*FEEL.recipe(Part::RAISED, Finish::Neutral)
};

/// The probe's Raised recipe with another rim colour: the same inset,
/// another look.
static TINTED_RAISED: Recipe = {
    let probe = *FEEL.recipe(Part::RAISED, Finish::Neutral);
    Recipe {
        states: [StateLook {
            border: Token::FloatRim,
            ..probe.states[0]
        }; STATES],
        ..probe
    }
};

/// The probe feel with a thicker Raised rim.
static THICK: Feel = Feel::new("Thick", with_raised(&THICK_RAISED), FEEL.scroll_metrics());

/// The probe feel with another Raised rim colour.
static TINTED: Feel = Feel::new("Tinted", with_raised(&TINTED_RAISED), FEEL.scroll_metrics());

/// The probe feel's recipes, with `raised` for every Raised finish.
const fn with_raised(raised: &'static Recipe) -> [[&'static Recipe; FINISHES]; PARTS] {
    let mut out = [[raised; FINISHES]; PARTS];
    let mut p = 0;
    while p < PARTS {
        if !Part::ALL[p].is(Part::RAISED) {
            let mut f = 0;
            while f < FINISHES {
                out[p][f] = FEEL.recipe(Part::ALL[p], Finish::ALL[f]);
                f += 1;
            }
        }
        p += 1;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Bench;

impl Tiles for Bench {
    fn sizing(&self, kind: TileKind) -> Option<Sizing> {
        let sizing = match kind {
            WIDE => Sizing::new(6, 3).with_tiers(AT_520),
            HEADED => Sizing::new(3, 2).with_header(24.0),
            CLIPPED => Sizing::new(3, 2).with_overflow(Overflow::Clip),
            LIST => Sizing::new(4, 2).with_overflow(Overflow::Scroll(ScrollAxes::Vertical)),
            PIXELS => Sizing::new(6, 3).with_tiers(Tiers::pixels(TierAxis::Width, &[1_000.0], 0.0)),
            STICKY => Sizing::new(6, 3).with_tiers(Tiers::points(TierAxis::Width, &[520.0], 40.0)),
            BARE => Sizing::new(3, 2).with_handles(Handles::NONE),
            FEED => Sizing::new(4, 2)
                .with_header(24.0)
                .with_overflow(Overflow::Scroll(ScrollAxes::Vertical))
                .with_tiers(Tiers::points(TierAxis::Width, &[300.0], 0.0)),
            SCALED => Sizing::new(6, 3).with_tiers(Tiers::pixels(TierAxis::Width, &[900.0], 0.0)),
            OVER => Sizing::new(3, 2),
            _ => return None,
        };
        Some(sizing)
    }

    fn view(&self, at: TileAt, ui: &mut Ui<'_>) {
        VIEWED.with(|log| log.borrow_mut().push(at));
        if at.kind == OVER {
            ui.row().show(|ui| {
                ui.sized(SizedBox::fixed(Size::new(2_000.0, 10.0)))
                    .show(|_| {});
            });
            return;
        }
        let tall = if matches!(at.kind, LIST | FEED) {
            1_000.0
        } else {
            0.0
        };
        ui.add(Spy {
            at,
            role: Role::Content,
            tall,
        });
    }

    fn header(&self, at: TileAt, ui: &mut Ui<'_>) {
        ui.add(Spy {
            at,
            role: Role::Header,
            tall: 0.0,
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Content,
    Header,
}

/// What a spy's Measure saw.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Seen {
    at: TileAt,
    role: Role,
    c: Constraints,
}

thread_local! {
    /// Every spy Measure on this thread, in order.
    static MEASURED: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
    /// Every content Build (a `Tiles::view` call) on this thread.
    static VIEWED: RefCell<Vec<TileAt>> = const { RefCell::new(Vec::new()) };
    /// The theme's chassis inset, in points, as a spy's Measure reads it
    /// from the look: what the frame's boxes must sit inside.
    static INSET: Cell<Option<f32>> = const { Cell::new(None) };
}

fn take<T>(log: &'static LocalKey<RefCell<Vec<T>>>) -> Vec<T> {
    log.with(|log| std::mem::take(&mut *log.borrow_mut()))
}

/// Empty `log`, keeping its room, so a counted frame's logging allocates
/// nothing.
fn clear<T>(log: &'static LocalKey<RefCell<Vec<T>>>) {
    log.with(|log| log.borrow_mut().clear());
}

/// Allocations `f` makes on this thread, and its result.
fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

/// `points` up to whole device pixels at `scale`, as the frame takes its
/// inset (a hair over a whole pixel stays on it).
fn snap_up(points: f32, scale: f32) -> f32 {
    ((points * scale) - 1.0e-3).ceil() / scale
}

/// A leaf that logs its Measures: as wide as it may be, and `tall` points
/// tall within its constraints.
#[derive(Clone, Copy, PartialEq)]
struct Spy {
    at: TileAt,
    role: Role,
    tall: f32,
}

impl Widget for Spy {
    type Body = SpyBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(90))
    }

    fn make() -> SpyBody {
        SpyBody(())
    }
}

struct SpyBody(());

impl Body for SpyBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let spy = rd.widget::<Spy>();
        let c = cx.constraints();
        let recipe = spy.look.recipe(rd, Part::RAISED, Finish::Neutral);
        INSET.with(|inset| inset.set(Some(chassis_inset(recipe))));
        MEASURED.with(|log| {
            log.borrow_mut().push(Seen {
                at: spy.at,
                role: spy.role,
                c,
            });
        });
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            c.min.width
        };
        Size::new(width, spy.tall.max(c.min.height).min(c.max.height))
    }
}

/// The bar's measure check: `tile`'s content was measured exactly once in
/// `log`, at `tier`, under `c`.
fn once_at(log: &[Seen], tile: TileId, tier: Tier, c: Constraints) -> Result<(), String> {
    once_under(log, tile, tier, Some(c))
}

/// [`once_at`], under `c` when it is `Some` (a scrolling content is
/// measured under its port's constraints, not its box's).
fn once_under(
    log: &[Seen],
    tile: TileId,
    tier: Tier,
    c: Option<Constraints>,
) -> Result<(), String> {
    let mine: Vec<&Seen> = log
        .iter()
        .filter(|seen| seen.at.id == tile && seen.role == Role::Content)
        .collect();
    match mine.as_slice() {
        [seen] if seen.at.tier == tier && c.is_none_or(|c| seen.c == c) => Ok(()),
        _ => Err(format!("{tile:?} at {tier:?} under {c:?}: {mine:?}")),
    }
}

#[derive(PartialEq)]
struct Screen(Dashboard<Bench>);

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(self.0);
    }
}

fn id(n: u64) -> TileId {
    TileId::new(n).expect("not 0")
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

/// `points` at `scale`, in whole device pixels.
fn px(points: u32, scale: f32) -> u32 {
    (points as f32 * scale).round() as u32
}

fn stamp() -> Stamp {
    Stamp::at(Instant::now())
}

/// A window showing one dashboard of `Bench` tiles.
struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    state: StateId<DashState>,
    page: StateId<ScrollState>,
    /// The tiles added, in draw order.
    tiles: Vec<(u64, TileKind)>,
    themes: Themes,
}

impl Window {
    fn new(width: u32, height: u32, scale: f32) -> Self {
        Self::open(width, height, scale, GridSpec::DEFAULT)
    }

    /// A window on a grid of `spec`.
    fn open(width: u32, height: u32, scale: f32, spec: GridSpec) -> Self {
        Self::open_with(width, height, scale, spec, 16, |dashboard, themes| {
            themes.root(Screen(dashboard))
        })
    }

    /// A window on a grid of `spec` for `capacity` tiles, whose root
    /// `root` makes from the dashboard and the themes.
    fn open_with<B: Body>(
        width: u32,
        height: u32,
        scale: f32,
        spec: GridSpec,
        capacity: u16,
        root: impl FnOnce(Dashboard<Bench>, Themes) -> B,
    ) -> Self {
        // Room for 64 tiles: each a frame, its content, a spy and three
        // handles, and the frame's two rows.
        let config = Config {
            nodes: 2_048,
            rows: 1_024,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(px(width, scale), px(height, scale), scale);
        let (themes, state, page): (Themes, _, _) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let state = DashState::with_capacity(&mut lease, spec, capacity);
            (themes, state, lease.insert_state(ScrollState::new))
        };
        let tiles = Bench;
        let phases = unrooted.root(root(Dashboard { state, page, tiles }, themes));
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            state,
            page,
            tiles: Vec::new(),
            themes,
        }
    }

    /// Hold `feel` in the window.
    fn switch_feel(&mut self, feel: &'static Feel) {
        let themes = self.themes;
        let mut lease = self.phases.lease();
        let id = themes.add_feel(&mut lease, feel);
        assert!(themes.set_feel(&mut lease, id), "a new feel");
    }

    fn add(&mut self, n: u64, kind: TileKind, at: Option<Rect>) {
        let mut lease = self.phases.lease();
        DashState::add(&mut lease, self.state, &Bench, id(n), kind, at).expect("room");
        self.tiles.push((n, kind));
    }

    /// A window with `tiles` added at `at` (`None`: first fit), framed
    /// once, its logs cleared.
    fn with(width: u32, height: u32, scale: f32, tiles: &[(u64, TileKind, Option<Rect>)]) -> Self {
        let mut window = Self::new(width, height, scale);
        for &(n, kind, at) in tiles {
            window.add(n, kind, at);
        }
        window.frame();
        take(&MEASURED);
        take(&VIEWED);
        window
    }

    fn viewport(&mut self, width: u32, height: u32, scale: f32) {
        self.phases
            .set_viewport(px(width, scale), px(height, scale), scale);
    }

    /// A frame: nothing deferred and no round cut short.
    fn frame(&mut self) -> Visits {
        self.frame_of(false)
    }

    /// A frame, a full one (every node writes its props) when `full`.
    fn frame_of(&mut self, full: bool) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        let frame = self.phases.frame(full, &mut self.delta);
        let step = self.phases.visits().since(before);
        assert_eq!(frame.deferred, 0, "no write is deferred: {step:?}");
        assert_eq!(step.round_caps(), 0, "no round cut short: {step:?}");
        step
    }

    /// Tile `n`'s frame: the grid's children are in draw order.
    fn tile(&self, n: u64) -> NodeId {
        let at = self
            .tiles
            .iter()
            .position(|&(tile, _)| tile == n)
            .expect("added");
        let grid = nodes_of::<GridBody<Bench>>(&self.phases)[0];
        let nodes = self.phases.nodes();
        nodes
            .children(grid)
            .expect("mounted")
            .iter()
            .nth(at)
            .expect("framed")
    }

    fn body(&self, frame: NodeId) -> &TileFrameBody<Bench> {
        self.phases.body(frame).expect("a tile frame")
    }

    fn kind(&self, n: u64) -> TileKind {
        let at = self.tiles.iter().find(|&&(tile, _)| tile == n);
        at.map(|&(_, kind)| kind).expect("added")
    }

    fn children(&self, node: NodeId) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        nodes.children(node).expect("mounted").iter().collect()
    }

    /// A frame's content: its child that is neither the grip nor a handle.
    fn content(&self, frame: NodeId) -> NodeId {
        let mut content = self.children(frame).into_iter().filter(|&child| {
            self.phases.body::<GripBody<Bench>>(child).is_none()
                && self.phases.body::<HandleBody>(child).is_none()
        });
        let found = content.next().expect("named");
        assert!(content.next().is_none(), "one content");
        found
    }

    fn rect(&self, node: NodeId) -> [f32; 4] {
        self.phases.rect(node).expect("mounted")
    }

    /// `node`'s origin in the window.
    fn origin(&self, node: NodeId) -> Point {
        let nodes = self.phases.nodes();
        let (mut x, mut y) = (0.0, 0.0);
        let mut next = Some(node);
        while let Some(at) = next {
            let [dx, dy, _, _] = self.rect(at);
            (x, y) = (x + dx, y + dy);
            next = nodes.node(at).and_then(|node| node.parent());
        }
        Point::new(x, y)
    }

    /// The theme's chassis inset as the frame takes it: up to whole device
    /// pixels.
    fn inset(&self) -> f32 {
        let inset = INSET.with(Cell::get).expect("a spy measured");
        assert!(inset > 0.0, "the probe theme's chassis has a rim");
        snap_up(inset, self.phases.scale())
    }

    /// Tile `n`'s inner box, its clip row's `[x0, y0, x1, y1]`: inside the
    /// chassis inset, the header strip included.
    fn inner(&self, n: u64) -> [f32; 4] {
        let Size { width, height } = self.size(self.tile(n));
        let inset = self.inset();
        [inset, inset, width - inset, height - inset]
    }

    /// Tile `n`'s content box in its frame, `[x, y, width, height]`: inside
    /// the theme's chassis inset and below its kind's header, each on whole
    /// device pixels. The content is placed at its origin.
    fn content_box(&self, n: u64) -> [f32; 4] {
        let frame = self.tile(n);
        let scale = self.phases.scale();
        let Size { width, height } = self.size(frame);
        let inset = self.inset();
        let header = snap(Bench.sizing(self.kind(n)).expect("a kind").header(), scale);
        let at = [inset, inset + header];
        let content = self.rect(self.content(frame));
        assert_eq!(content[..2], at, "tile {n}'s content at its box's origin");
        [
            at[0],
            at[1],
            width - 2.0 * inset,
            height - 2.0 * inset - header,
        ]
    }

    /// The size a frame measured at: the grid's tight constraints, not its
    /// rect, which the phases snap to device pixels.
    fn size(&self, frame: NodeId) -> Size {
        let c = self.phases.constraints(frame).expect("a laid-out frame");
        assert_eq!(c.min, c.max, "the grid gives a frame its cell");
        c.max
    }

    /// Whether tile `n`'s content scrolls.
    fn scrolls(&self, n: u64) -> bool {
        let sizing = Bench.sizing(self.kind(n)).expect("a kind");
        matches!(sizing.overflow(), Overflow::Scroll(_))
    }

    /// The constraints tile `n`'s content is due under its kind's overflow,
    /// on the device grid as kui-core commits them.
    fn due(&self, n: u64) -> Constraints {
        let [_, _, w, h] = self.content_box(n);
        let size = Size::new(w, h);
        let due = match Bench.sizing(self.kind(n)).expect("a kind").overflow() {
            Overflow::Clip => Constraints::loose(size),
            _ => Constraints::tight(size),
        };
        due.snap(self.phases.scale())
    }

    /// The tier tile `n`'s box reaches, from the tier it has.
    fn pick(&self, n: u64) -> Tier {
        let frame = self.tile(n);
        let tiers = Bench.sizing(self.kind(n)).expect("a kind").tiers();
        tiers.pick(
            self.size(frame),
            self.phases.scale(),
            self.body(frame).tier(),
        )
    }

    /// The bar, for tiles `tiles` after a frame whose spy log is `log`:
    /// each frame's tier is its box's; its content is committed under its
    /// box as its overflow says; a content measured in the frame was
    /// measured once, at that tier, under those constraints; and so was a
    /// header measured in it, under its strip.
    fn bar(&self, tiles: &[u64], log: &[Seen]) {
        for &n in tiles {
            let frame = self.tile(n);
            let tier = self.body(frame).tier().expect("a tier");
            assert_eq!(tier, self.pick(n), "tile {n}'s tier is its box's");
            let due = self.due(n);
            let content = self.content(frame);
            assert_eq!(
                self.phases.constraints(content),
                Some(due),
                "tile {n}: frame {:?} content {:?} scale {}",
                self.rect(frame),
                self.rect(content),
                self.phases.scale()
            );
            if log
                .iter()
                .any(|seen| seen.at.id == id(n) && seen.role == Role::Content)
            {
                let c = (!self.scrolls(n)).then_some(due);
                once_under(log, id(n), tier, c).unwrap_or_else(|e| panic!("tile {n}: {e}"));
            }
            let headers: Vec<&Seen> = log
                .iter()
                .filter(|seen| seen.at.id == id(n) && seen.role == Role::Header)
                .collect();
            if !headers.is_empty() {
                let scale = self.phases.scale();
                let header = Bench.sizing(self.kind(n)).expect("a kind").header();
                let [_, _, w, _] = self.content_box(n);
                let strip = Constraints::tight(Size::new(w, snap(header, scale))).snap(scale);
                assert!(
                    matches!(headers.as_slice(), [seen] if seen.at.tier == tier && seen.c == strip),
                    "tile {n}'s header once, at {tier:?} under {strip:?}: {headers:?}"
                );
            }
        }
    }

    fn send(&mut self, input: Input) -> Visits {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    fn point_at(&mut self, at: Point) {
        self.send(Input::Move { at, stamp: stamp() });
    }

    fn wheel(&mut self, dy: f32) {
        self.send(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: stamp(),
        });
    }

    /// Tile `n`'s rows written in the last frame: lift, clip.
    fn written(&self, n: u64) -> [Option<kui_records::RowLocal>; 2] {
        let frame = self.tile(n);
        let rows = self.phases.nodes().node(frame).expect("mounted").rows();
        [0, 1].map(|k| {
            let id = rows.get(k).expect("two rows");
            let mut writes = self.delta.rows().iter().filter(|w| w.id == id);
            let row = writes.next().map(|w| w.row);
            assert!(writes.next().is_none(), "one write a row");
            row
        })
    }
}

/// The bar, across adds, resizes up and down, and a scale change, for
/// fitted, clipped, headed, pixel-tiered and a headed scrolling kind with
/// tiers: every tile's tier is its box's, its content is committed under
/// its box, and each content measured is measured once, at its tier,
/// before anything paints. Nothing is deferred and no round is cut
/// short.
#[test]
fn a_tier_change_measures_the_content_once_at_its_real_size_before_paint() {
    let tiles = [1, 2, 3, 4, 5];
    let mut window = Window::new(1_000, 800, 1.0);
    for (n, kind) in [(1, WIDE), (2, HEADED), (3, CLIPPED), (4, PIXELS), (5, FEED)] {
        window.add(n, kind, None);
    }
    window.frame();
    window.bar(&tiles, &take(&MEASURED));
    for (width, scale) in [
        (1_300, 1.0),
        (1_000, 1.0),
        (1_300, 2.0),
        (900, 2.0),
        (1_300, 1.5),
    ] {
        window.viewport(width, 800, scale);
        window.frame();
        let log = take(&MEASURED);
        window.bar(&tiles, &log);
        if width == 900 {
            let feed = window.body(window.tile(5)).tier();
            assert_eq!(feed, Some(Tier(0)), "288 points: below 300");
        }
        // Every box changed: each content was measured, once.
        for n in tiles {
            let measured = log
                .iter()
                .any(|seen| seen.at.id == id(n) && seen.role == Role::Content);
            assert!(measured, "{n} at {width}");
        }
    }
    // The headed, scrolling kind crossed its threshold both ways: 288
    // points at 900, back to 420 at 1300.
    let feed = window.body(window.tile(5)).tier();
    assert_eq!(feed, Some(Tier(1)));
}

/// How a test-local frame gets its content's tier.
#[derive(Clone, Copy)]
enum Way {
    /// As the tile frame does: ask for the Build first, and skip the
    /// content on a yes.
    Ask,
    /// Measure the content, then ask: two measures.
    AskAfter,
    /// ADR-057's tier cell: written in Measure, read in Build.
    Cell(StateId<TierCell>),
}

kui_core::state! {
    struct TierCell {
        tier: Local<Tier>,
    }
}

/// A root that names a spy at its tier, got `way`.
struct Switcher {
    look: Look,
    way: Way,
    built: Option<Tier>,
    want: Cell<Option<Tier>>,
}

impl Body for Switcher {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        match self.way {
            Way::Cell(st) => self.built = Some(*rd.local(&rd.state(st).tier)),
            Way::Ask | Way::AskAfter => {
                if let Some(want) = self.want.get_mut().take() {
                    self.built = Some(want);
                }
            }
        }
        let at = TileAt {
            id: id(1),
            kind: WIDE,
            tier: self.built.unwrap_or_default(),
        };
        Ui::new(cx.kids(), rd, self.look).add(Spy {
            at,
            role: Role::Content,
            tall: 0.0,
        });
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = cx.constraints().max;
        let tier = AT_520.pick(size, cx.scale(), self.built);
        let child = cx.first_child();
        let measure = |cx: &mut MeasureCx<'_>| {
            if let Some(child) = child {
                let _ = cx.measure(child, Constraints::tight(size));
            }
        };
        match self.way {
            Way::Ask => {
                if self.built != Some(tier) && cx.request_build() {
                    self.want.set(Some(tier));
                    return size;
                }
                measure(cx);
            }
            Way::AskAfter => {
                measure(cx);
                if self.built != Some(tier) && cx.request_build() {
                    self.want.set(Some(tier));
                }
            }
            Way::Cell(st) => {
                if self.built != Some(tier) {
                    cx.update(st, move |cell: &mut TierCell, marks| {
                        cell.tier.set(marks, tier);
                    });
                }
                measure(cx);
            }
        }
        size
    }
}

/// A switcher's box crossing 520 points: the frame's deferred count and
/// its spy log.
fn cross(way: impl FnOnce(&mut kui_core::phase::Lease<'_>) -> Way) -> (usize, Vec<Seen>) {
    let config = Config {
        strict_phase_writes: false,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(484, 300, 1.0);
    let (look, way) = {
        let mut lease = unrooted.lease();
        (THEME.install(&mut lease).look(), way(&mut lease))
    };
    let mut phases = unrooted.root(Switcher {
        look,
        way,
        built: None,
        want: Cell::new(None),
    });
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(false, &mut delta);
    take(&MEASURED);
    phases.set_viewport(634, 300, 1.0);
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    (frame.deferred, take(&MEASURED))
}

/// The bar's two controls, on a test-local frame whose box crosses 520
/// points. The tile frame's way passes the bar's check: nothing deferred,
/// and the content measured once, at the new tier, under the new box.
/// ADR-057's tier cell, written in Measure and read in Build, is deferred
/// a frame, and the content is measured at the old tier. Measuring the
/// content before asking measures it twice.
#[test]
fn the_bars_controls_fail_it() {
    let due = Constraints::tight(Size::new(634.0, 300.0));
    let (deferred, log) = cross(|_| Way::Ask);
    assert_eq!(deferred, 0);
    assert_eq!(once_at(&log, id(1), Tier(1), due), Ok(()));

    let (deferred, log) = cross(|lease| {
        Way::Cell(lease.insert_state(|cx| TierCell {
            tier: cx.local(Tier(0)),
        }))
    });
    assert!(deferred > 0, "the cell's reader waits a frame");
    assert!(once_at(&log, id(1), Tier(1), due).is_err(), "{log:?}");
    assert_eq!(once_at(&log, id(1), Tier(0), due), Ok(()), "the old tier");

    let (deferred, log) = cross(|_| Way::AskAfter);
    assert_eq!(deferred, 0);
    assert!(once_at(&log, id(1), Tier(1), due).is_err(), "{log:?}");
    assert_eq!(log.len(), 2, "measured twice: {log:?}");
}

/// ADR-027's switch: a 6-column tile is 484 points wide in a 1000-point
/// window and 634 in a 1300-point one. Crossing 520 changes the tier in
/// the same frame, in the same frame node, with one content Build, and
/// the content is never left at no size.
#[test]
fn adr_027s_520_point_switch_lands_in_one_frame_with_one_content_build() {
    let mut window = Window::with(1_000, 800, 1.0, &[(1, WIDE, None)]);
    let frame = window.tile(1);
    assert_eq!(window.rect(frame)[2], 484.0);
    assert_eq!(window.body(frame).tier(), Some(Tier(0)));
    for (width, wide, tier) in [(1_300, 634.0, Tier(1)), (1_000, 484.0, Tier(0))] {
        window.viewport(width, 800, 1.0);
        let step = window.frame();
        assert_eq!(window.tile(1), frame, "the same frame node");
        assert_eq!(window.rect(frame)[2], wide);
        assert_eq!(window.body(frame).tier(), Some(tier));
        let at = TileAt {
            id: id(1),
            kind: WIDE,
            tier,
        };
        assert_eq!(take(&VIEWED), [at], "one content Build at {width}");
        // The frame's Build and its content's: two Builds in the frame.
        assert_eq!(step.lane(BUILD), 2, "{step:?}");
        let [_, _, w, h] = window.content_box(1);
        let content = window.content(frame);
        assert_eq!(window.rect(content)[2..], [w, h], "never at no size");
        assert!(w > 0.0 && h > 0.0);
        once_at(
            &take(&MEASURED),
            id(1),
            tier,
            Constraints::tight(Size::new(w, h)),
        )
        .expect("measured once");
    }
}

/// A resize that keeps every tile's tier builds nothing: each content is
/// measured once under its new box, at the tier it had.
#[test]
fn a_resize_that_keeps_the_tier_builds_nothing() {
    let mut window = Window::with(1_300, 800, 1.0, &[(1, WIDE, None), (2, CLIPPED, None)]);
    let before = [1, 2].map(|n| window.body(window.tile(n)).tier());
    window.viewport(1_360, 800, 1.0);
    let step = window.frame();
    assert_eq!(step.lane(BUILD), 0, "{step:?}");
    assert!(take(&VIEWED).is_empty());
    assert_eq!([1, 2].map(|n| window.body(window.tile(n)).tier()), before);
    let log = take(&MEASURED);
    window.bar(&[1, 2], &log);
    assert_eq!(log.len(), 2, "each content once: {log:?}");
}

/// A device-pixel tier follows the scale: a 634-point box is 634 pixels at
/// scale 1, below 1000, and 1268 at scale 2, above it. A point tier stays.
#[test]
fn a_scale_change_moves_a_pixel_tier_and_not_a_point_tier() {
    let tiles = [(1, PIXELS, None), (2, WIDE, Some(Rect::new(6, 0, 6, 3)))];
    let mut window = Window::with(1_300, 800, 1.0, &tiles);
    let tiers = |window: &Window| [1, 2].map(|n| window.body(window.tile(n)).tier());
    assert_eq!(tiers(&window), [Some(Tier(0)), Some(Tier(1))]);
    window.viewport(1_300, 800, 2.0);
    window.frame();
    assert_eq!(tiers(&window), [Some(Tier(1)), Some(Tier(1))]);
    let at = TileAt {
        id: id(1),
        kind: PIXELS,
        tier: Tier(1),
    };
    assert_eq!(take(&VIEWED), [at], "only the pixel tier's content builds");
    window.bar(&[1, 2], &take(&MEASURED));
    window.viewport(1_300, 800, 1.0);
    window.frame();
    assert_eq!(tiers(&window), [Some(Tier(0)), Some(Tier(1))]);
}

/// A `Fit` content that fits counts no overflow in the frames that lay
/// it out, through a resize, at each scale and at odd pixel sizes, in a
/// window holding only content that fits (the dashboard's page scrolls
/// and is not counted). The control: a `Fit` content far wider than its
/// box counts, and the row that put its child out is named.
#[test]
fn a_fit_content_that_fits_counts_no_overflow() {
    for scale in [1.0_f32, 1.25, 1.75] {
        for width in [1_000_u32, 1_037] {
            let mut window = Window::new(width, 800, scale);
            window.add(1, WIDE, None);
            window.add(2, HEADED, None);
            window.add(3, BARE, None);
            let step = window.frame();
            assert!(step.placements() > 0, "the control: laid out");
            let last = window.phases.last_overflow();
            assert_eq!(step.overflows(), 0, "{width} pt at {scale}: {last:?}");
            window.viewport(width - 37, 761, scale);
            let step = window.frame();
            assert!(step.placements() > 0, "the control: laid out again");
            let last = window.phases.last_overflow();
            assert_eq!(step.overflows(), 0, "resized at {scale}: {last:?}");
        }
    }
    let mut window = Window::new(1_000, 800, 1.0);
    window.add(1, OVER, None);
    assert_eq!(window.frame().overflows(), 1);
    let last = window.phases.last_overflow().expect("named");
    assert_eq!(last.site, OverflowSite::Place);
    let content = window.content(window.tile(1));
    assert_eq!(Some(last.node), window.children(content).first().copied());
}

/// Fit gives the content exactly its box and Clip at most its box; each
/// frame's clip row is its inner box (a headed kind's header strip
/// included) under its lift row, and the lift row is an identity under
/// the frame's origin.
#[test]
fn fit_and_clip_constrain_the_content_and_the_clip_row_is_the_inner_box() {
    let mut window = Window::new(1_000, 800, 1.0);
    for (n, kind) in [(1, WIDE), (2, CLIPPED), (3, HEADED)] {
        window.add(n, kind, None);
    }
    window.frame();
    for (n, overflow) in [(1, Overflow::Fit), (2, Overflow::Clip), (3, Overflow::Fit)] {
        let [_, _, w, h] = window.content_box(n);
        let size = Size::new(w, h);
        let due = match overflow {
            Overflow::Fit => Constraints::tight(size),
            _ => Constraints::loose(size),
        };
        let content = window.content(window.tile(n));
        assert_eq!(
            window.phases.constraints(content),
            Some(due),
            "{overflow:?}"
        );
        let [lift, clip] = window.written(n).map(|row| row.expect("written at mount"));
        assert_eq!(lift.kind, RowKind::Affine as u32);
        assert_eq!(lift.opacity, 1.0);
        assert_eq!(clip.kind, RowKind::Clip as u32);
        assert_eq!(clip.params, window.inner(n), "the inner box");
        assert_eq!(clip.opacity, 1.0);
        // The lift hangs from the frame's origin row, the clip from the lift.
        let node = window.phases.nodes().node(window.tile(n)).expect("mounted");
        let index = |row: kui_records::PropId| RowIndex::new(row.index()).ok();
        let origin = node.origin_row().and_then(index);
        assert!(origin.is_some(), "a segment root has an origin row");
        assert_eq!(lift.parent(), origin);
        assert_eq!(clip.parent(), node.rows().get(0).and_then(index));
    }
    // The headed kind's clip takes in its header: it starts above the
    // content.
    let [_, y, _, _] = window.content_box(3);
    assert_eq!(window.inner(3)[1], y - 24.0);
    // The clipped content is as small as it asks: no height.
    let content = window.content(window.tile(2));
    assert_eq!(window.rect(content)[3], 0.0);
}

/// Props write only what changed: a Props run with the box unchanged
/// writes no row, a full frame writes both, and a resize that keeps the
/// tier writes the clip row's
/// new box alone.
#[test]
fn a_props_run_writes_only_the_rows_that_changed() {
    let mut window = Window::with(1_300, 800, 1.0, &[(1, WIDE, None)]);
    let frame = window.tile(1);
    window
        .phases
        .lease()
        .dirty(frame, LaneBits::from_bits(1 << PROPS));
    let step = window.frame();
    assert_eq!(step.lane(PROPS), 1, "the frame's Props ran: {step:?}");
    assert_eq!(window.written(1), [None, None], "nothing changed");
    // A full frame writes both, changed or not.
    window.frame_of(true);
    assert!(window.written(1).iter().all(Option::is_some), "a full pass");
    window.viewport(1_360, 800, 1.0);
    window.frame();
    let [lift, clip] = window.written(1);
    assert_eq!(lift, None, "the lift row did not change");
    let [x, y, w, h] = window.content_box(1);
    assert_eq!(clip.map(|row| row.params), Some([x, y, x + w, y + h]));
}

/// A frame too small for its chassis's rim has no inner area: its clip row
/// has no box and hides what is under it.
#[test]
fn a_frame_with_no_inner_area_hides_its_content() {
    let tiny = GridSpec {
        row: 2,
        gap: 0,
        margin: 0,
        breakpoints: Breakpoints::new(&[Breakpoint {
            cols: 12,
            min_col: 1,
        }]),
        compact: Compact::Vertical,
    };
    let mut window = Window::open(120, 100, 1.0, tiny);
    window.add(1, WIDE, None);
    window.frame();
    // 60 by 6 points: the rim's inset takes all 6 of its height.
    assert_eq!(window.rect(window.tile(1))[2..], [60.0, 6.0]);
    let clip = window.written(1)[1].expect("written at mount");
    assert_eq!((clip.params, clip.opacity), ([0.0; 4], 0.0));
    // The control: a tile with room has a box and shows.
    let mut roomy = Window::new(1_000, 800, 1.0);
    roomy.add(1, WIDE, None);
    roomy.frame();
    let clip = roomy.written(1)[1].expect("written at mount");
    assert_eq!(clip.opacity, 1.0);
}

/// A tile's own scroll takes the wheel until its end, then the page does.
#[test]
fn a_tiles_scroll_hands_the_wheel_to_the_page_at_its_end() {
    let mut tiles = vec![(1, LIST, Some(Rect::new(0, 0, 4, 2)))];
    tiles.extend((2..=9).map(|n| (n, CLIPPED, None)));
    let mut window = Window::with(1_000, 300, 1.0, &tiles);
    let content = window.content(window.tile(1));
    let [_, _, w, h] = window.rect(content);
    let at = window.origin(content);
    window.point_at(Point::new(at.x + w / 2.0, at.y + h / 2.0));
    let inner = DashState::scroll_state(&window.phases.lease(), window.state, id(1))
        .expect("a scrolling kind's state");
    let offsets = |window: &mut Window| {
        let lease = window.phases.lease();
        [inner, window.page].map(|state| ScrollState::get_offset(&lease, state)[1])
    };
    let mut wheels = 0;
    loop {
        let [before, _] = offsets(&mut window);
        window.wheel(-20.0);
        let [after, page] = offsets(&mut window);
        if after == before {
            break;
        }
        assert_eq!(page, 0.0, "the tile's scroll took it");
        wheels += 1;
        assert!(wheels < 100, "the tile's scroll ends");
    }
    let [end, page] = offsets(&mut window);
    assert!(
        end > 0.0 && wheels > 1,
        "the tile scrolled {wheels} times to {end}"
    );
    assert!(page > 0.0, "the page took the wheel at the tile's end");
    window.wheel(-20.0);
    assert_eq!(offsets(&mut window), [end, page + 20.0]);
}

/// A kind with hysteresis keeps its tier in the frame: shrunk to a box
/// between 480 and 520 points it keeps tier 1, where a fresh window shows
/// tier 0. The control: a kind with none shows the fresh window's tier.
#[test]
fn hysteresis_is_kept_in_the_frame() {
    let tiles = [(1, STICKY, None), (2, WIDE, Some(Rect::new(6, 0, 6, 3)))];
    let mut window = Window::with(1_300, 800, 1.0, &tiles);
    let tiers = |window: &Window| [1, 2].map(|n| window.body(window.tile(n)).tier());
    assert_eq!(tiers(&window), [Some(Tier(1)); 2]);
    window.viewport(1_036, 800, 1.0);
    window.frame();
    let wide = window.rect(window.tile(1))[2];
    assert!(480.0 < wide && wide < 520.0, "in the band: {wide}");
    assert_eq!(tiers(&window), [Some(Tier(1)), Some(Tier(0))]);
    let fresh = Window::with(1_036, 800, 1.0, &tiles);
    assert_eq!(tiers(&fresh), [Some(Tier(0)); 2]);
    window.bar(&[1, 2], &take(&MEASURED));
    // Below the band, it drops.
    window.viewport(960, 800, 1.0);
    window.frame();
    assert!(window.rect(window.tile(1))[2] < 480.0);
    assert_eq!(tiers(&window), [Some(Tier(0)); 2]);
}

/// The grip heads a kind with a header: the app's header is laid out in
/// its strip, the content below it, and over it the cursor is an open
/// hand. A kind with no header has no grip.
#[test]
fn the_grip_heads_its_tile_and_shows_an_open_hand() {
    let tiles = [(1, HEADED, None), (2, WIDE, Some(Rect::new(0, 2, 6, 3)))];
    let mut window = Window::with(1_000, 800, 1.0, &tiles);
    let frame = window.tile(1);
    let grips = nodes_of::<GripBody<Bench>>(&window.phases);
    assert_eq!(grips.len(), 1, "the headed tile's alone");
    let grip = grips[0];
    assert_eq!(window.children(frame)[0], grip);
    let [x, y, w, _] = window.content_box(1);
    assert_eq!(window.rect(grip), [x, x, w, 24.0]);
    assert_eq!(y, x + 24.0, "the content below the header");
    let header = window.children(grip)[0];
    assert_eq!(
        window.phases.constraints(header),
        Some(Constraints::tight(Size::new(w, 24.0)))
    );
    let at = window.origin(grip);
    window.point_at(Point::new(at.x + w / 2.0, at.y + 12.0));
    assert_eq!(window.phases.take_cursor(), Some(CursorIcon::Grab));
    let at = window.origin(window.content(frame));
    window.point_at(Point::new(at.x + w / 2.0, at.y + 20.0));
    assert_eq!(window.phases.take_cursor(), Some(CursorIcon::Default));
}

/// The handles are mounted on the right, bottom and corner strips, and are
/// inert: a hit on one is the frame's. A kind with none has none.
#[test]
fn the_handles_are_mounted_and_inert() {
    let tiles = [(1, WIDE, None), (2, BARE, Some(Rect::new(0, 3, 3, 2)))];
    let mut window = Window::with(1_000, 800, 1.0, &tiles);
    let frame = window.tile(1);
    let handles: Vec<NodeId> = window
        .children(frame)
        .into_iter()
        .filter(|&child| window.phases.body::<HandleBody>(child).is_some())
        .collect();
    let [x0, y0, w, h] = window.content_box(1);
    let (x1, y1) = (x0 + w, y0 + h);
    let t = 6.0;
    let strips = [
        [x1 - t, y0, t, h - t],
        [x0, y1 - t, w - t, t],
        [x1 - t, y1 - t, t, t],
    ];
    assert_eq!(
        handles.iter().map(|&n| window.rect(n)).collect::<Vec<_>>(),
        strips
    );
    let at = window.origin(frame);
    for [x, y, w, h] in strips {
        let point = Point::new(at.x + x + w / 2.0, at.y + y + h / 2.0);
        assert_eq!(window.phases.hit(point), Some(frame), "inert at {point:?}");
    }
    let bare = window.tile(2);
    assert!(
        window
            .children(bare)
            .iter()
            .all(|&child| window.phases.body::<HandleBody>(child).is_none())
    );
}

/// The frame's box picks the tier, not the content's: a 525-point frame
/// (on a grid of six 85-point columns and 3-point gaps) reaches 520, though
/// its content inside the rim is 515 points wide.
#[test]
fn the_frames_box_picks_the_tier_not_the_contents() {
    let six = GridSpec {
        row: 64,
        gap: 3,
        margin: 0,
        breakpoints: Breakpoints::new(&[Breakpoint {
            cols: 6,
            min_col: 1,
        }]),
        compact: Compact::Vertical,
    };
    let mut window = Window::open(525, 800, 1.0, six);
    window.add(1, WIDE, None);
    window.frame();
    assert_eq!(window.rect(window.tile(1))[2], 525.0);
    let [_, _, w, _] = window.content_box(1);
    assert!(w < 520.0, "the content is {w} wide");
    assert_eq!(window.body(window.tile(1)).tier(), Some(Tier(1)));
    window.bar(&[1], &take(&MEASURED));
}

/// A device-pixel tier moves with the scale alone: a 6-column tile in a
/// 1004-point window is 490 points at either scale, 490 pixels at 1 and
/// 980 at 2, across 900. The tier and the content's Build land in the
/// frame the scale changes.
#[test]
fn a_scale_alone_moves_a_pixel_tier() {
    let mut window = Window::with(1_004, 800, 1.0, &[(1, SCALED, None)]);
    let frame = window.tile(1);
    assert_eq!(window.size(frame).width, 490.0);
    assert_eq!(window.body(frame).tier(), Some(Tier(0)));
    window.viewport(1_004, 800, 2.0);
    let step = window.frame();
    assert_eq!(window.size(frame).width, 490.0, "the same box in points");
    assert_eq!(window.body(frame).tier(), Some(Tier(1)));
    let at = TileAt {
        id: id(1),
        kind: SCALED,
        tier: Tier(1),
    };
    assert_eq!(take(&VIEWED), [at], "the content built in that frame");
    assert_eq!(
        step.lane(BUILD),
        2,
        "the frame's and its content's: {step:?}"
    );
    window.bar(&[1], &take(&MEASURED));
}

/// A root that asks its dashboard's size at half its width, dry, before it
/// lays the dashboard out in the whole window.
struct Query(Dashboard<Bench>, Look);

impl Body for Query {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        Ui::new(cx.kids(), rd, self.1).add(self.0);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        if let Some(dashboard) = cx.first_child() {
            let half = Size::new(c.max.width / 2.0, c.max.height);
            let _ = cx.size_of(dashboard, Constraints::tight(half));
            cx.measure(dashboard, c);
        }
        c.max
    }
}

/// A dry query at another box asks nothing and keeps nothing: with a
/// tiered kind and one held by its hysteresis, a query at half the width
/// before the commit at the same box builds nothing, and a later Build of
/// each frame keeps the tier its box has.
#[test]
fn a_dry_query_at_another_box_keeps_no_tier() {
    let tiles = [(1, STICKY, None), (2, WIDE, Some(Rect::new(6, 0, 6, 3)))];
    let mut window = Window::open_with(1_300, 800, 1.0, GridSpec::DEFAULT, 16, |d, themes| {
        Query(d, themes.look())
    });
    for &(n, kind, at) in &tiles {
        window.add(n, kind, at);
    }
    window.frame();
    // In the band: the sticky kind holds its wide tier, the other drops.
    window.viewport(1_036, 800, 1.0);
    window.frame();
    let tiers = |window: &Window| [1, 2].map(|n| window.body(window.tile(n)).tier());
    assert_eq!(tiers(&window), [Some(Tier(1)), Some(Tier(0))]);
    take(&VIEWED);
    // The query again, the commit at the same box.
    let root = window.phases.root();
    window
        .phases
        .lease()
        .dirty(root, LaneBits::from_bits(1 << MEASURE));
    let step = window.frame();
    assert_eq!(step.lane(BUILD), 0, "{step:?}");
    assert_eq!(tiers(&window), [Some(Tier(1)), Some(Tier(0))]);
    // Each frame built again keeps its box's tier.
    for n in [1, 2] {
        let frame = window.tile(n);
        window
            .phases
            .lease()
            .dirty(frame, LaneBits::from_bits(1 << BUILD));
    }
    window.frame();
    assert_eq!(tiers(&window), [Some(Tier(1)), Some(Tier(0))]);
    assert!(take(&VIEWED).is_empty(), "no content built again");
}

thread_local! {
    /// While set, the widths a [`Shifter`] lays its dashboard out at, one a
    /// layout round.
    static SHIFT: Cell<Option<[f32; 3]>> = const { Cell::new(None) };
    /// The round a [`Shifter`] is at.
    static ROUND: Cell<usize> = const { Cell::new(0) };
}

/// A root that lays its dashboard out in the window, or, while [`SHIFT`]
/// holds three widths, at each in turn, asking for its own Build after the
/// first two, so one frame runs three rounds.
struct Shifter(Dashboard<Bench>, Look);

impl Body for Shifter {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        Ui::new(cx.kids(), rd, self.1).add(self.0);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let mut size = c.max;
        if let Some(widths) = SHIFT.with(Cell::get) {
            let round = ROUND.with(Cell::get);
            size.width = widths[round.min(2)];
            if round < 2 && cx.request_build() {
                ROUND.with(|at| at.set(round + 1));
            }
        }
        if let Some(dashboard) = cx.first_child() {
            cx.measure(dashboard, Constraints::tight(size));
        }
        c.max
    }
}

/// A refused ask measures the content as it is: a frame whose box crosses
/// 520 three times in one frame builds twice, the most a node builds in a
/// frame, and the third ask is refused. Its content is then measured at
/// the tier it has, under the new box, not left at no size, and the new
/// tier lands the next frame.
#[test]
fn a_refused_ask_measures_the_content_at_its_tier() {
    let mut window = Window::open_with(1_000, 800, 1.0, GridSpec::DEFAULT, 16, |d, themes| {
        Shifter(d, themes.look())
    });
    window.add(1, WIDE, None);
    window.frame();
    let frame = window.tile(1);
    assert_eq!(window.body(frame).tier(), Some(Tier(0)));
    take(&MEASURED);
    take(&VIEWED);
    SHIFT.with(|shift| shift.set(Some([1_300.0, 1_000.0, 1_300.0])));
    ROUND.with(|round| round.set(0));
    let root = window.phases.root();
    window
        .phases
        .lease()
        .dirty(root, LaneBits::from_bits(1 << MEASURE));
    window.delta.reset();
    let shifted = window.phases.frame(false, &mut window.delta);
    SHIFT.with(|shift| shift.set(None));
    assert!(shifted.deferred > 0, "the third ask waits a frame");
    let tiers: Vec<Tier> = take(&VIEWED).iter().map(|at| at.tier).collect();
    assert_eq!(tiers, [Tier(1), Tier(0)], "two Builds, the most a frame");
    // Refused: the content at its tier, 0, under the 634-point box.
    assert_eq!(window.size(frame).width, 634.0);
    assert_eq!(window.body(frame).tier(), Some(Tier(0)));
    let log = take(&MEASURED);
    let last = log
        .iter()
        .rev()
        .find(|seen| seen.role == Role::Content)
        .expect("measured");
    assert_eq!((last.at.tier, last.c), (Tier(0), window.due(1)));
    let content = window.content(frame);
    let [_, _, w, h] = window.rect(content);
    assert!(w > 0.0 && h > 0.0, "not at no size");
    // The next frame takes the box's tier.
    window.frame();
    assert_eq!(window.body(frame).tier(), Some(Tier(1)));
    window.bar(&[1], &take(&MEASURED));
}

/// The frame's boxes follow the theme's inset: a feel whose Raised rim
/// is 3 points (an inset of 6 where the probe's is 5) moves each content's
/// origin, its constraints and the clip row in the frame it is held in.
#[test]
fn a_feel_with_another_inset_moves_the_boxes_in_its_frame() {
    let tiles = [(1, WIDE, None), (2, HEADED, None)];
    let mut window = Window::with(1_300, 800, 1.0, &tiles);
    let before = [1, 2].map(|n| (window.content_box(n), window.inner(n)));
    window.switch_feel(&THICK);
    window.frame();
    assert_eq!(INSET.with(Cell::get), Some(6.0), "the thick rim's inset");
    for (i, n) in [1, 2].into_iter().enumerate() {
        let (content, inner) = (window.content_box(n), window.inner(n));
        assert_eq!(content[0], 6.0, "tile {n}'s content inside the new rim");
        assert_ne!((content, inner), before[i], "tile {n} moved");
        let clip = window.written(n)[1].expect("the clip row written");
        assert_eq!(clip.params, inner, "tile {n}'s new inner box");
    }
    // Each content is committed under its new box. The spy reads the
    // theme too, so its own Measure runs at its old box before the
    // frame's: the last measure is under the new one.
    let log = take(&MEASURED);
    for n in [1, 2] {
        let content = window.content(window.tile(n));
        assert_eq!(window.phases.constraints(content), Some(window.due(n)));
        let last = log
            .iter()
            .rev()
            .find(|seen| seen.at.id == id(n) && seen.role == Role::Content)
            .expect("measured");
        assert_eq!(last.c, window.due(n), "tile {n}");
    }
}

/// A feel with the same inset and another look repaints the frames and
/// writes no row: a Paint whose clip box did not change asks for no Props.
#[test]
fn a_repaint_with_the_clip_unchanged_runs_no_props() {
    let tiles = [(1, WIDE, None), (2, HEADED, None), (3, CLIPPED, None)];
    let mut window = Window::with(1_300, 800, 1.0, &tiles);
    window.switch_feel(&TINTED);
    let step = window.frame();
    assert!(step.lane(PAINT) >= 3, "the frames repainted: {step:?}");
    assert_eq!(step.lane(PROPS), 0, "no Props: {step:?}");
    assert_eq!(INSET.with(Cell::get), Some(5.0), "the same inset");
}

/// The first resize of 64 frames and the first crossing of their tier
/// allocate nothing, each counted as kui-app runs it: the frame, then the
/// hover re-test after its present (F-742). Each frame's Paint asks for
/// its Props, into room kui-core reserves from the window's node count
/// (F-519: before, the first resize's frame read 6). The re-test after
/// the first resize refits the grid's hit index, whose refit list is
/// reserved when the index is built (before, it read 6), and the
/// crossing's Measure defers every tile's read list in one run, into
/// lists reserved from the node count (before, it read 4). After that no
/// resize allocates, whether it keeps the tier or crosses it, down or up.
/// No pointer is in the window, so the re-test runs no hit test.
#[test]
fn the_first_resize_and_crossing_of_64_frames_allocate_nothing() {
    let mut window = Window::open_with(1_300, 800, 1.0, GridSpec::DEFAULT, 64, |d, themes| {
        themes.root(Screen(d))
    });
    for n in 1..=64 {
        window.add(n, WIDE, None);
    }
    let now = Instant::now();
    window.frame();
    // The adds' re-test builds the grid's hit index, as in kui-app.
    window.phases.rehover(now);
    let mut resize = |width: u32, crosses: bool| {
        clear(&MEASURED);
        clear(&VIEWED);
        window.viewport(width, 800, 1.0);
        let (frame, step) = allocations(|| window.frame());
        assert_eq!(step.lane(BUILD) > 0, crosses, "at {width}: {step:?}");
        assert!(
            step.lane(PROPS) >= 64,
            "at {width}, every frame's Props ran: {step:?}"
        );
        let (rehover, ()) = allocations(|| window.phases.rehover(now));
        (frame, rehover)
    };
    assert_eq!(resize(1_360, false), (0, 0), "the first resize");
    assert_eq!(resize(1_000, true), (0, 0), "the first crossing");
    assert_eq!(resize(1_300, true), (0, 0), "the crossing back");
    for (width, crosses) in [(1_360, false), (1_000, true), (1_300, true)] {
        assert_eq!(
            resize(width, crosses),
            (0, 0),
            "a warm resize to {width} allocates nothing"
        );
    }
    let tier = window.body(window.tile(64)).tier();
    assert_eq!(tier, Some(Tier(1)), "crossed down and back up");
}

kui_core::state! {
    /// Tracked cells read by [`HeaderReadTiles`] through `ui.read` / `ui.state`.
    struct HeaderModel {
        rev: Local<u32>,
        body_rev: Local<u32>,
    }
}

thread_local! {
    static HEADER_REVS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static BODY_REVS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HeaderReadTiles {
    model: StateId<HeaderModel>,
}

impl Tiles for HeaderReadTiles {
    fn sizing(&self, kind: TileKind) -> Option<Sizing> {
        (kind == HEADED).then(|| Sizing::new(3, 2).with_header(24.0))
    }

    fn header(&self, _at: TileAt, ui: &mut Ui<'_>) {
        let rev = *ui.read(&ui.state(self.model).rev);
        HEADER_REVS.with(|log| log.borrow_mut().push(rev));
    }

    fn view(&self, _at: TileAt, ui: &mut Ui<'_>) {
        let rev = *ui.read(&ui.state(self.model).body_rev);
        BODY_REVS.with(|log| log.borrow_mut().push(rev));
    }
}

#[derive(PartialEq)]
struct HeaderReadScreen(Dashboard<HeaderReadTiles>);

impl Component for HeaderReadScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(self.0);
    }
}

/// Both `Tiles::header` (via `GripBody::build`) and `Tiles::view` (via
/// `TileContent`) receive a `Ui` backed by the Build reader (`Ui::new`),
/// so reading tracked state through `ui.read` / `ui.state` works without
/// panicking and re-runs only the node that read the changed cell.
#[test]
fn tiles_header_and_view_can_read_tracked_state_through_ui() {
    HEADER_REVS.with(|log| log.borrow_mut().clear());
    BODY_REVS.with(|log| log.borrow_mut().clear());
    let config = Config {
        nodes: 256,
        rows: 128,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(1_200, 800, 1.0);
    let (themes, model, state, page, tiles) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let model = lease.insert_state(|cx| HeaderModel {
            rev: cx.local(1),
            body_rev: cx.local(10),
        });
        let tiles = HeaderReadTiles { model };
        let state = DashState::new(&mut lease, GridSpec::DEFAULT);
        DashState::add(&mut lease, state, &tiles, id(1), HEADED, None).expect("room");
        let page = lease.insert_state(ScrollState::new);
        (themes, model, state, page, tiles)
    };
    let mut phases = unrooted.root(themes.root(HeaderReadScreen(Dashboard { state, page, tiles })));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(
        HEADER_REVS.with(|log| log.borrow_mut().drain(..).collect::<Vec<_>>()),
        [1]
    );
    assert_eq!(
        BODY_REVS.with(|log| log.borrow_mut().drain(..).collect::<Vec<_>>()),
        [10]
    );

    // Updating the header cell rebuilds the grip alone, not TileContent.
    phases.lease().update(model, |m, marks| m.rev.set(marks, 2));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let step = phases.visits().since(before);
    assert_eq!(step.lane(BUILD), 1, "only GripBody rebuilt: {step:?}");
    assert_eq!(
        HEADER_REVS.with(|log| log.borrow_mut().drain(..).collect::<Vec<_>>()),
        [2]
    );
    assert!(
        BODY_REVS.with(|log| log.borrow().is_empty()),
        "TileContent stayed clean"
    );

    // Updating the content cell rebuilds TileContent alone, not GripBody.
    phases
        .lease()
        .update(model, |m, marks| m.body_rev.set(marks, 11));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let step = phases.visits().since(before);
    assert_eq!(step.lane(BUILD), 1, "only TileContent rebuilt: {step:?}");
    assert!(
        HEADER_REVS.with(|log| log.borrow().is_empty()),
        "GripBody stayed clean"
    );
    assert_eq!(
        BODY_REVS.with(|log| log.borrow_mut().drain(..).collect::<Vec<_>>()),
        [11]
    );
}
