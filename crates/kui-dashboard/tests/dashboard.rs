//! The dashboard end to end, headless: tiles on whole pixels at each
//! scale, the visits of an add and a remove, capacity and the refusals, a
//! full state over four breakpoints, a destroyed state's scroll states, a
//! settled dashboard's idle frame, a sparse dashboard that fills its
//! window, viewports too small for the grid, a dry query above it, a
//! breakpoint switch, a dashboard shown with another state, and a 24-tile
//! dashboard whose page scrolls with no dashboard work and no allocation.

use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{Input, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Constraints, Size};
use kui_core::node::NodeId;
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, Lease, MEASURE, MeasureCx, PAINT, PLACE, PROPS, Phases, Rd,
    StateId, lane,
};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_dashboard::{
    Breakpoint, Breakpoints, DashError, DashState, Dashboard, DashboardBody, Geometry, GridBody,
    GridSpec, Overflow, Rect, Sizing, TileAt, TileId, TileKind, Tiles,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::probe::THEME;
use kui_widgets::{Component, Look, ScrollAxes, ScrollFrameBody, ScrollState, Themes, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 1_024,
    edits: 256,
    ids: 512,
};

const CARD: TileKind = TileKind(0);
const PANEL: TileKind = TileKind(1);
const LIST: TileKind = TileKind(2);

/// Three kinds: a 3×2 card, a 6×3 panel, and a 4×2 list that scrolls.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Desk;

impl Tiles for Desk {
    fn sizing(&self, kind: TileKind) -> Option<Sizing> {
        match kind {
            CARD => Some(Sizing::new(3, 2)),
            PANEL => Some(Sizing::new(6, 3)),
            LIST => Some(Sizing::new(4, 2).with_overflow(Overflow::Scroll(ScrollAxes::Vertical))),
            _ => None,
        }
    }

    fn view(&self, _at: TileAt, _ui: &mut Ui<'_>) {}
}

#[derive(PartialEq)]
struct Screen(Dashboard<Desk>);

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(self.0);
    }
}

kui_core::state! {
    /// Which state a [`Switcher`] shows.
    pub struct Which {
        pub at: Local<StateId<DashState>>,
    }
}

/// A screen showing one dashboard, with the state `which` names.
#[derive(PartialEq)]
struct Switcher {
    which: StateId<Which>,
    page: StateId<ScrollState>,
}

impl Component for Switcher {
    fn view(&self, ui: &mut Ui<'_>) {
        let state = *ui.read(&ui.state(self.which).at);
        ui.add(Dashboard {
            state,
            page: self.page,
            tiles: Desk,
        });
    }
}

/// A root that lays its dashboard out in the whole window, then asks its
/// size at half its width, dry: a grid that kept what that query measured
/// would place its tiles by it.
struct Probe(Dashboard<Desk>, Look);

impl Body for Probe {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        Ui::new(cx.kids(), rd, self.1).add(self.0);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        if let Some(dashboard) = cx.first_child() {
            let half = Size::new(c.max.width / 2.0, c.max.height);
            cx.measure(dashboard, c);
            let _ = cx.size_of(dashboard, Constraints::loose(half));
        }
        c.max
    }
}

fn id(n: u64) -> TileId {
    TileId::new(n).expect("not 0")
}

fn lanes(visits: Visits) -> [u64; 5] {
    [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| visits.lane(lane))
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

/// Allocations `f` makes on this thread, and its result.
fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

/// `points` at `scale`, in whole device pixels.
fn px(points: u32, scale: f32) -> u32 {
    (points as f32 * scale).round() as u32
}

/// A window showing one dashboard of the default grid.
struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    state: StateId<DashState>,
    page: StateId<ScrollState>,
}

impl Window {
    fn new(width: u32, height: u32, scale: f32, capacity: u16) -> Self {
        Self::with_spec(width, height, scale, GridSpec::DEFAULT, capacity)
    }

    fn with_spec(width: u32, height: u32, scale: f32, spec: GridSpec, capacity: u16) -> Self {
        Self::open(
            width,
            height,
            scale,
            spec,
            capacity,
            |dashboard, themes, _| themes.root(Screen(dashboard)),
        )
    }

    /// A window whose root `root` makes from the dashboard, the themes
    /// and a lease for any state it needs.
    fn open<B: Body>(
        width: u32,
        height: u32,
        scale: f32,
        spec: GridSpec,
        capacity: u16,
        root: impl FnOnce(Dashboard<Desk>, Themes, &mut Lease<'_>) -> B,
    ) -> Self {
        // Room for a full state: each tile is a frame, its content and its
        // three handles, and the frame's two rows.
        let config = Config {
            nodes: 2_048,
            rows: 1_024,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(px(width, scale), px(height, scale), scale);
        let (body, state, page) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let state = DashState::with_capacity(&mut lease, spec, capacity);
            let page = lease.insert_state(ScrollState::new);
            let tiles = Desk;
            let dashboard = Dashboard { state, page, tiles };
            (root(dashboard, themes, &mut lease), state, page)
        };
        let phases = unrooted.root(body);
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            state,
            page,
        }
    }

    /// A viewport of `width` by `height` points at `scale`.
    fn viewport(&mut self, width: u32, height: u32, scale: f32) {
        self.phases
            .set_viewport(px(width, scale), px(height, scale), scale);
    }

    fn frame(&mut self) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        let frame = self.phases.frame(false, &mut self.delta);
        assert_eq!(frame.deferred, 0, "no write is deferred");
        self.phases.visits().since(before)
    }

    fn add(&mut self, n: u64, kind: TileKind) -> Result<Rect, DashError> {
        self.add_at(n, kind, None)
    }

    fn add_at(&mut self, n: u64, kind: TileKind, at: Option<Rect>) -> Result<Rect, DashError> {
        let mut lease = self.phases.lease();
        DashState::add(&mut lease, self.state, &Desk, id(n), kind, at).map(|(rect, _)| rect)
    }

    fn remove(&mut self, n: u64) -> Result<(), DashError> {
        DashState::remove(&mut self.phases.lease(), self.state, id(n))
    }

    fn geometry(&mut self) -> Geometry {
        self.geometry_of(self.state).expect("placed")
    }

    fn geometry_of(&mut self, st: StateId<DashState>) -> Option<Geometry> {
        DashState::geometry(&self.phases.lease(), st)
    }

    /// The tiles' nodes, in draw order.
    fn tiles(&self) -> Vec<NodeId> {
        let grid = nodes_of::<GridBody<Desk>>(&self.phases)[0];
        let nodes = self.phases.nodes();
        nodes.children(grid).expect("mounted").iter().collect()
    }

    fn rect(&self, node: NodeId) -> [f32; 4] {
        self.phases.rect(node).expect("mounted")
    }

    /// Each tile's rect in device pixels from the grid's origin.
    fn tile_px(&self) -> Vec<[i32; 4]> {
        let scale = self.phases.scale();
        self.tiles()
            .into_iter()
            .map(|tile| self.rect(tile).map(|v| (v * scale).round() as i32))
            .collect()
    }

    fn wheel(&mut self, dy: f32) -> Visits {
        self.pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: Stamp::at(Instant::now()),
        });
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }
}

/// Five cards at 1000 points at scales 1, 1.5 and 2, and at an odd width
/// at 1.25: each sits on its cells, by the geometry's whole pixels, and
/// the grid is as tall as its rows.
#[test]
fn tiles_sit_on_their_cells_in_whole_pixels() {
    for (width, scale) in [(1_000, 1.0), (1_000, 1.5), (1_000, 2.0), (997, 1.25)] {
        let mut window = Window::new(width, 600, scale, 16);
        for n in 1..=5 {
            window.add(n, CARD).expect("room");
        }
        window.frame();
        let geometry = window.geometry();
        let points = px(width, scale) as f32 / scale;
        assert_eq!(geometry, Geometry::new(&GridSpec::DEFAULT, points, scale));
        let cells = [(0, 0), (3, 0), (6, 0), (9, 0), (0, 2)];
        let want: Vec<[i32; 4]> = cells
            .iter()
            .map(|&(x, y)| geometry.rect_px(Rect::new(x, y, 3, 2)))
            .collect();
        assert_eq!(window.tile_px(), want, "{width} points at scale {scale}");
        if (width, scale) == (1_000, 1.0) {
            assert_eq!(want[1], [12 + 3 * 82, 8, 3 * 74 + 2 * 8, 2 * 64 + 8]);
        }
        let grid = nodes_of::<GridBody<Desk>>(&window.phases)[0];
        let height = window.rect(grid)[3];
        assert_eq!(height, geometry.points(geometry.height_px(4)));
        for n in 1..=5 {
            let rect = DashState::rect(&window.phases.lease(), window.state, id(n));
            let (x, y) = cells[n as usize - 1];
            assert_eq!(rect, Some(Rect::new(x, y, 3, 2)));
        }
    }
}

/// An add builds the grid and mounts the new tile (its frame builds twice:
/// at mount it has no tier, and its Measure asks for the Build that names
/// its content and handles), and every other tile's entry answers its
/// Measure. One that fills a hole leaves the page alone;
/// one that adds rows measures the page's port too, whose run commits the
/// grid again from its entry. A remove builds and measures the grid, and
/// the others hit. A scrolling kind's own scroll state goes with its tile.
#[test]
fn an_add_or_a_remove_builds_the_grid_once_and_hits_the_other_tiles() {
    let mut window = Window::new(1_000, 600, 1.0, 16);
    for n in 1..=7 {
        window.add(n, CARD).expect("room");
    }
    window.frame();
    // Rows 0-1 hold four cards and rows 2-3 three: the eighth fills the hole.
    assert_eq!(window.add(8, CARD), Ok(Rect::new(9, 2, 3, 2)));
    let step = window.frame();
    // Build: the grid, the new frame twice, its content and 3 handles.
    // Measure: the same nodes. Place: each once. The new frame paints its
    // chassis, and the mount marks the Props of the 5 new nodes. The grid
    // places its 8 tiles and the new frame its 4 children.
    assert_eq!(lanes(step), [7, 7, 6, 1, 5], "{step:?}");
    assert_eq!(
        (step.layout_hits(), step.placements()),
        (7, 12),
        "the other tiles hit: {step:?}"
    );
    // A list below them: two more rows.
    assert_eq!(window.add(9, LIST), Ok(Rect::new(0, 4, 4, 2)));
    // Its 4 of 12 columns, scaled to the nearest: 3 of 8 and 1 of 4.
    let lease = window.phases.lease();
    let spans = [1, 2].map(|bp| DashState::rect_at(&lease, window.state, id(9), bp).map(|r| r.w));
    assert_eq!(spans, [Some(3), Some(1)]);
    let step = window.frame();
    // The new tile is 10 nodes, its content in a scroll (frame, port, bar,
    // and the bar's grip slot and grip): 12 Builds with the grid and the
    // second frame Build, 12 Measures with them, 11 Places, 4 Paints (the
    // tile frame and its scroll's three segments), and each node's first
    // Props. And the page: the port's Measure, whose run hits the grid, its
    // Place and Props, the bar's Paint and Props, and its grip slot's Props
    // (the extent moved). The placements: 9 tiles, the frame's 4 children,
    // the tile scroll's port, bar, content, grip slot and grip, and the
    // page's grid.
    assert_eq!(lanes(step), [12, 13, 12, 5, 13], "{step:?}");
    assert_eq!(
        (step.layout_hits(), step.placements()),
        (9, 19),
        "the other tiles and the grid hit: {step:?}"
    );
    let scroll = DashState::scroll_state(&window.phases.lease(), window.state, id(9))
        .expect("a scrolling kind's state");
    assert!(window.phases.lease().state(scroll).is_some());
    assert_eq!(window.tiles().len(), 9);

    window.remove(9).expect("there");
    let step = window.frame();
    // The grid's Build, Measure and Place, and the page's lanes as above.
    assert_eq!(lanes(step), [1, 2, 2, 1, 3], "{step:?}");
    assert_eq!(
        (step.layout_hits(), step.placements()),
        (9, 9),
        "the tiles and the grid hit: {step:?}"
    );
    assert!(
        window.phases.lease().state(scroll).is_none(),
        "gone with its tile"
    );
    assert_eq!(window.tiles().len(), 8);
    assert_eq!(window.remove(9), Err(DashError::Unknown(id(9))));
}

/// Once settled, a frame runs nothing and the window asks for none.
#[test]
fn a_settled_dashboard_is_idle() {
    let mut window = Window::new(1_000, 600, 2.0, 16);
    for (n, kind) in [(1, CARD), (2, PANEL), (3, LIST), (4, CARD)] {
        window.add(n, kind).expect("room");
    }
    window.frame();
    let step = window.frame();
    assert_eq!(lanes(step), [0; 5], "{step:?}");
    assert!(!window.phases.wants_frame());
}

/// The capacity holds: past it an add is refused and changes nothing; a
/// removed tile's slot is taken again, under a new generation.
#[test]
fn an_add_past_the_capacity_is_refused() {
    let mut window = Window::new(1_000, 600, 1.0, 2);
    let lease = window.phases.lease();
    assert_eq!(DashState::capacity(&lease, window.state), 2);
    window.add(1, CARD).expect("room");
    window.add(2, CARD).expect("room");
    let first = DashState::token(&window.phases.lease(), window.state, id(1)).expect("there");
    assert_eq!(window.add(3, CARD), Err(DashError::Full));
    window.remove(1).expect("there");
    window.add(3, CARD).expect("a free slot");
    let lease = window.phases.lease();
    let reused = DashState::token(&lease, window.state, id(3)).expect("there");
    assert_eq!(reused.slot(), first.slot(), "the freed slot");
    assert_ne!(reused.generation(), first.generation());
    let order: Vec<TileId> = DashState::tiles(&lease, window.state)
        .map(|(tile, _)| tile)
        .collect();
    assert_eq!(order, [id(2), id(3)], "the new tile is drawn on top");
    window.frame();
    // The grid places each tile by its slot, not its place in the order.
    let geometry = window.geometry();
    let want: Vec<[i32; 4]> = [2, 3]
        .map(|n| {
            let rect = DashState::rect(&window.phases.lease(), window.state, id(n));
            geometry.rect_px(rect.expect("there"))
        })
        .into();
    assert_eq!(window.tile_px(), want);
    assert_ne!(want[0], want[1]);
    let state = window.state;
    let mut lease = window.phases.lease();
    let big = DashState::with_capacity(&mut lease, GridSpec::DEFAULT, 1_000);
    assert_eq!(DashState::capacity(&lease, big), 256, "taken to the most");
    assert!(DashState::destroy(&mut lease, state));
    assert!(!DashState::destroy(&mut lease, state));
}

/// Destroying a dashboard's state removes its tiles' scroll states with
/// it.
#[test]
fn a_destroyed_state_takes_its_tiles_scroll_states() {
    let mut window = Window::new(1_000, 600, 1.0, 16);
    let mut lease = window.phases.lease();
    let st = DashState::with_capacity(&mut lease, GridSpec::DEFAULT, 4);
    DashState::add(&mut lease, st, &Desk, id(1), LIST, None).expect("room");
    DashState::add(&mut lease, st, &Desk, id(2), CARD, None).expect("room");
    let scroll = DashState::scroll_state(&lease, st, id(1)).expect("a scrolling kind's state");
    assert!(lease.state(scroll).is_some());
    assert!(DashState::destroy(&mut lease, st));
    assert!(lease.state(scroll).is_none(), "gone with its dashboard");
}

/// A full state over four breakpoints: 256 cards, a third of them removed
/// and others added in their slots, sit on their own cells at every
/// breakpoint, none over another and each inside the columns.
#[test]
fn a_full_state_keeps_each_breakpoints_arrangement() {
    const FOUR: GridSpec = GridSpec {
        breakpoints: Breakpoints::new(&[
            Breakpoint {
                cols: 12,
                min_col: 64,
            },
            Breakpoint {
                cols: 8,
                min_col: 64,
            },
            Breakpoint {
                cols: 6,
                min_col: 64,
            },
            Breakpoint {
                cols: 4,
                min_col: 64,
            },
        ]),
        ..GridSpec::DEFAULT
    };
    let mut window = Window::with_spec(1_000, 600, 1.0, FOUR, 256);
    for n in 1..=256 {
        window.add(n, CARD).expect("room");
    }
    assert_eq!(window.add(257, CARD), Err(DashError::Full));
    for n in (1..=256).step_by(3) {
        window.remove(n).expect("there");
    }
    for n in (1..=256).step_by(3) {
        window.add(1_000 + n, CARD).expect("a free slot");
    }
    let overlap =
        |a: Rect, b: Rect| a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
    for (breakpoint, width) in [(0, 1_000), (1, 700), (2, 500), (3, 300)] {
        window.viewport(width, 600, 1.0);
        window.frame();
        let geometry = window.geometry();
        assert_eq!(geometry.breakpoint(), breakpoint, "at {width}");
        let lease = window.phases.lease();
        let rects: Vec<Rect> = DashState::tiles(&lease, window.state)
            .map(|(tile, _)| {
                DashState::rect_at(&lease, window.state, tile, breakpoint).expect("there")
            })
            .collect();
        assert_eq!(rects.len(), 256);
        for (i, &a) in rects.iter().enumerate() {
            assert!(a.x + a.w <= geometry.cols(), "{a:?} at {width}");
            for &b in &rects[i + 1..] {
                assert!(!overlap(a, b), "{a:?} and {b:?} at {width}");
            }
        }
        let want: Vec<[i32; 4]> = rects.iter().map(|&rect| geometry.rect_px(rect)).collect();
        assert_eq!(window.tile_px(), want, "on their cells at {width}");
    }
}

/// Each refusal changes nothing.
#[test]
fn a_bad_add_is_refused_and_changes_nothing() {
    let mut window = Window::new(1_000, 600, 1.0, 16);
    window.add(1, CARD).expect("room");
    window.frame();
    assert_eq!(window.add(1, PANEL), Err(DashError::Duplicate(id(1))));
    assert_eq!(
        window.add(2, TileKind(9)),
        Err(DashError::UnknownKind(TileKind(9)))
    );
    for at in [
        Rect::new(10, 0, 3, 2),
        Rect::new(0, 4, 0, 2),
        Rect::new(0, u16::MAX, 1, 1),
    ] {
        assert_eq!(
            window.add_at(2, CARD, Some(at)),
            Err(DashError::OutOfGrid),
            "{at:?}"
        );
    }
    assert_eq!(
        window.add_at(2, CARD, Some(Rect::new(2, 1, 3, 2))),
        Err(DashError::Overlap)
    );
    let step = window.frame();
    assert_eq!(lanes(step), [0; 5], "nothing changed: {step:?}");
    let at = Rect::new(9, 4, 3, 2);
    assert_eq!(window.add_at(2, CARD, Some(at)), Ok(at));
    window.frame();
    let lease = window.phases.lease();
    assert_eq!(DashState::rows(&lease, window.state), 6);
    assert!(DashState::edited(&lease, window.state, 0));
    assert!(!DashState::edited(&lease, window.state, 1));
    // The narrower breakpoints place it by first fit, its span scaled.
    assert_eq!(
        DashState::rect_at(&lease, window.state, id(2), 1),
        Some(Rect::new(2, 0, 2, 2))
    );
    assert_eq!(
        DashState::rect_at(&lease, window.state, id(2), 2),
        Some(Rect::new(1, 0, 1, 2))
    );
}

/// A dashboard with one tile still fills its window, so the pointer and
/// the wheel below the tile reach its page.
#[test]
fn a_sparse_dashboard_fills_its_window() {
    let mut window = Window::new(1_000, 600, 1.0, 16);
    window.add(1, CARD).expect("room");
    window.frame();
    let dashboard = nodes_of::<DashboardBody<Desk>>(&window.phases)[0];
    assert_eq!(window.rect(dashboard), [0.0, 0.0, 1_000.0, 600.0]);
    let page = nodes_of::<ScrollFrameBody>(&window.phases)[0];
    assert_eq!(window.phases.hit(Point::new(500.0, 500.0)), Some(page));
    assert_eq!(window.phases.hit(Point::new(990.0, 590.0)), Some(page));
}

/// Viewports narrower than the grid's least width, and none at all, lay
/// out without a panic: columns of a pixel at least, every box finite.
#[test]
fn viewports_too_small_for_the_grid_do_not_panic() {
    let mut window = Window::new(0, 0, 1.0, 16);
    for (n, kind) in [(1, CARD), (2, PANEL), (3, LIST)] {
        window.add(n, kind).expect("room");
    }
    for (width, height, scale) in [(0, 0, 1.0), (100, 50, 2.0), (1, 1, 1.5), (5_000, 40, 1.0)] {
        window.viewport(width, height, scale);
        window.frame();
        let geometry = window.geometry();
        assert!(geometry.col() >= 1 && geometry.row() >= 1, "{geometry:?}");
        for px in window.tile_px() {
            assert!(
                px[2] >= geometry.col() && px[3] >= geometry.row(),
                "{px:?} at {width}"
            );
        }
    }
}

/// A dry query of the dashboard's size at another width, above it, leaves
/// the grid as the window's width places it.
#[test]
fn a_dry_query_above_the_dashboard_leaves_the_grid() {
    let mut plain = Window::new(1_000, 600, 1.0, 16);
    let mut probed = Window::open(
        1_000,
        600,
        1.0,
        GridSpec::DEFAULT,
        16,
        |dashboard, themes, _| Probe(dashboard, themes.look()),
    );
    for window in [&mut plain, &mut probed] {
        for (n, kind) in [(1, CARD), (2, PANEL), (3, CARD), (4, LIST)] {
            window.add(n, kind).expect("room");
        }
        window.frame();
    }
    assert_eq!(probed.geometry(), plain.geometry());
    assert_eq!(
        probed.geometry().breakpoint(),
        0,
        "the window's, not the query's"
    );
    assert_eq!(probed.tile_px(), plain.tile_px());
    let step = probed.frame();
    assert_eq!(lanes(step), [0; 5], "settled: {step:?}");
}

/// A width that changes the breakpoint builds nothing and writes no cell:
/// each breakpoint keeps its own arrangement, and the grid places it.
#[test]
fn a_breakpoint_switch_builds_nothing_and_moves_no_cell() {
    let mut window = Window::new(1_000, 600, 1.0, 16);
    for n in 1..=8 {
        window.add(n, CARD).expect("room");
    }
    window.frame();
    let cells = |window: &mut Window, breakpoint| -> Vec<Rect> {
        let lease = window.phases.lease();
        (1..=8)
            .filter_map(|n| DashState::rect_at(&lease, window.state, id(n), breakpoint))
            .collect()
    };
    let before = [cells(&mut window, 0), cells(&mut window, 1)];
    window.viewport(700, 600, 1.0);
    let step = window.frame();
    assert_eq!(step.lane(BUILD), 0, "{step:?}");
    let geometry = window.geometry();
    assert_eq!((geometry.breakpoint(), geometry.cols()), (1, 8));
    assert_eq!([cells(&mut window, 0), cells(&mut window, 1)], before);
    let want: Vec<[i32; 4]> = before[1]
        .iter()
        .map(|&rect| geometry.rect_px(rect))
        .collect();
    assert_eq!(window.tile_px(), want);
    assert_eq!(want[1], [10 + 2 * 86, 8, 2 * 78 + 8, 2 * 64 + 8]);
    window.viewport(1_000, 600, 1.0);
    let step = window.frame();
    assert_eq!(step.lane(BUILD), 0, "{step:?}");
    assert_eq!(window.geometry().breakpoint(), 0);
}

/// A dashboard shown with another state publishes its geometry to that
/// state, even an equal one; the first keeps the geometry it was last
/// placed at, and gets the one it is shown at when it is shown again.
#[test]
fn a_dashboard_shown_with_another_state_publishes_to_it() {
    let mut made = None;
    let mut window = Window::open(
        1_000,
        600,
        1.0,
        GridSpec::DEFAULT,
        16,
        |dashboard, themes, lease| {
            let other = DashState::with_capacity(lease, GridSpec::DEFAULT, 16);
            let which = lease.insert_state(|cx| Which {
                at: cx.local(dashboard.state),
            });
            made = Some((other, which));
            themes.root(Switcher {
                which,
                page: dashboard.page,
            })
        },
    );
    let (first, (other, which)) = (window.state, made.expect("made"));
    for st in [first, other] {
        let mut lease = window.phases.lease();
        for n in 1..=3 {
            DashState::add(&mut lease, st, &Desk, id(n), CARD, None).expect("room");
        }
    }
    let show = |window: &mut Window, st| {
        let mut lease = window.phases.lease();
        lease.update(which, |which, marks| which.at.set(marks, st));
    };
    window.frame();
    let wide = Geometry::new(&GridSpec::DEFAULT, 1_000.0, 1.0);
    assert_eq!(window.geometry_of(first), Some(wide));
    assert_eq!(window.geometry_of(other), None, "not placed yet");
    show(&mut window, other);
    window.frame();
    assert_eq!(window.geometry_of(other), Some(wide), "the state shown");
    window.viewport(700, 600, 1.0);
    window.frame();
    let narrow = Geometry::new(&GridSpec::DEFAULT, 700.0, 1.0);
    assert_eq!(window.geometry_of(other), Some(narrow));
    assert_eq!(window.geometry_of(first), Some(wide), "where it was placed");
    show(&mut window, first);
    window.frame();
    assert_eq!(window.geometry_of(first), Some(narrow), "where it is shown");
    let lease = window.phases.lease();
    let want: Vec<[i32; 4]> = (1..=3)
        .map(|n| narrow.rect_px(DashState::rect(&lease, first, id(n)).expect("there")))
        .collect();
    assert_eq!(window.tile_px(), want, "its cells at the breakpoint shown");
}

/// The lane's done bar: a 24-tile static dashboard's page scrolls with no
/// dashboard work (only the page's port and bar Props) and no allocation,
/// over 16 frames, with the counter's control first.
#[test]
fn a_24_tile_dashboard_scrolls_with_no_dashboard_work() {
    let mut window = Window::new(1_000, 600, 2.0, 64);
    for n in 1..=24 {
        window.add(n, CARD).expect("room");
    }
    window.frame();
    window.frame();
    window.pending.push(Input::Move {
        at: Point::new(500.0, 300.0),
        stamp: Stamp::at(Instant::now()),
    });
    window.phases.dispatch(&mut window.pending, Instant::now());
    window.frame();
    for _ in 0..4 {
        window.wheel(-10.0);
    }
    // The count's control: a box made here is counted.
    let (planted, boxed) = allocations(|| std::hint::black_box(Box::new(7_u64)));
    drop(boxed);
    assert_eq!(planted, 1, "the counter counts this thread");
    let before = ScrollState::get_offset(&window.phases.lease(), window.page);
    let mut sum = [0; 5];
    let mut work = (0, 0);
    let (allocs, ()) = allocations(|| {
        for _ in 0..16 {
            let step = window.wheel(-10.0);
            for (total, n) in sum.iter_mut().zip(lanes(step)) {
                *total += n;
            }
            work.0 += step.layout_hits();
            work.1 += step.placements();
        }
    });
    let after = ScrollState::get_offset(&window.phases.lease(), window.page);
    assert_eq!(after[1], before[1] + 160.0, "the page scrolled");
    assert_eq!(
        sum,
        [0, 0, 0, 0, 32],
        "the page's port and bar Props alone, each frame"
    );
    assert_eq!(work, (0, 0), "no layout");
    assert_eq!(allocs, 0, "16 scrolling frames allocate nothing");
    // The lanes' control: a scroll past the end changes nothing at all.
    for _ in 0..40 {
        window.wheel(-20.0);
    }
    let step = window.wheel(-20.0);
    assert_eq!(lanes(step), [0; 5], "clamped at the end: {step:?}");
}
