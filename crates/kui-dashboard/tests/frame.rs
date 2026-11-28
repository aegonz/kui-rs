//! The tile frame end to end, headless: a tier change measures the content
//! once, at its real size, before anything paints (and the bar's two
//! controls, a tier cell and a measure before the ask, fail it); ADR-027's
//! 520-point switch in one frame; a resize that keeps the tier builds
//! nothing; device-pixel tiers follow the scale; Fit and Clip constraints
//! and the clip row; a frame with no inner area hides its content; a
//! tile's scroll handing the wheel to the page at its end; hysteresis kept
//! in the frame; Props that write only what changed; the grip; and inert
//! handles.

use std::cell::{Cell, RefCell};
use std::thread::LocalKey;
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{CursorIcon, Input, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Constraints, Size, snap};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind};
use kui_core::phase::{BUILD, Body, BuildCx, Config, MeasureCx, PROPS, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_dashboard::{
    Breakpoint, Breakpoints, Compact, DashState, Dashboard, GridBody, GridSpec, GripBody,
    HandleBody, Handles, Overflow, Rect, Sizing, Tier, TierAxis, Tiers, TileAt, TileFrameBody,
    TileId, TileKind, Tiles,
};
use kui_records::{DeltaCapacity, FrameDelta, RowIndex, RowKind};
use kui_widgets::probe::THEME;
use kui_widgets::{
    Component, Finish, Look, Part, ScrollAxes, ScrollState, Themes, Ui, Widget, WidgetProps,
    chassis_inset,
};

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
            _ => return None,
        };
        Some(sizing)
    }

    fn view(&self, at: TileAt, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        VIEWED.with(|log| log.borrow_mut().push(at));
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

    fn header(&self, at: TileAt, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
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
        let recipe = spy.look.recipe(rd, Part::Raised, Finish::Neutral);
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
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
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
}

impl Window {
    fn new(width: u32, height: u32, scale: f32) -> Self {
        Self::open(width, height, scale, GridSpec::DEFAULT)
    }

    /// A window on a grid of `spec`.
    fn open(width: u32, height: u32, scale: f32, spec: GridSpec) -> Self {
        let config = Config {
            nodes: 1_024,
            rows: 256,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(px(width, scale), px(height, scale), scale);
        let (themes, state, page): (Themes, _, _) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let state = DashState::with_capacity(&mut lease, spec, 16);
            (themes, state, lease.insert_state(ScrollState::new))
        };
        let tiles = Bench;
        let phases = unrooted.root(themes.root(Screen(Dashboard { state, page, tiles })));
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            state,
            page,
            tiles: Vec::new(),
        }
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

    /// Tile `n`'s content box in its frame, `[x, y, width, height]`: inside
    /// the theme's chassis inset and below its kind's header, each on whole
    /// device pixels. The content is placed at its origin.
    fn content_box(&self, n: u64) -> [f32; 4] {
        let frame = self.tile(n);
        let scale = self.phases.scale();
        let Size { width, height } = self.size(frame);
        let inset = INSET.with(Cell::get).expect("a spy measured");
        assert!(inset > 0.0, "the probe theme's chassis has a rim");
        let inset = snap(inset, scale);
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
    /// box as its overflow says; and a content measured in the frame was
    /// measured once, at that tier, under those constraints.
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
        Ui::new(cx.kids(), self.look).add(Spy {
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

/// Fit gives the content exactly its box and Clip at most its box; each
/// frame's clip row is its inner box under its lift row, and the lift row
/// is an identity under the frame's origin.
#[test]
fn fit_and_clip_constrain_the_content_and_the_clip_row_is_the_inner_box() {
    let mut window = Window::new(1_000, 800, 1.0);
    for (n, kind) in [(1, WIDE), (2, CLIPPED)] {
        window.add(n, kind, None);
    }
    window.frame();
    for (n, overflow) in [(1, Overflow::Fit), (2, Overflow::Clip)] {
        let [x, y, w, h] = window.content_box(n);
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
        assert_eq!(clip.params, [x, y, x + w, y + h], "the inner box");
        assert_eq!(clip.opacity, 1.0);
        // The lift hangs from the frame's origin row, the clip from the lift.
        let node = window.phases.nodes().node(window.tile(n)).expect("mounted");
        let index = |row: kui_records::PropId| RowIndex::new(row.index()).ok();
        let origin = node.origin_row().and_then(index);
        assert!(origin.is_some(), "a segment root has an origin row");
        assert_eq!(lift.parent(), origin);
        assert_eq!(clip.parent(), node.rows().get(0).and_then(index));
    }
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
