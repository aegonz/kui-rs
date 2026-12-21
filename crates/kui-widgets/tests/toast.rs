//! Toasts: a life that ends with no input, the pointer stopping every
//! clock, a covered window, the fixed places, a sheet over them, the
//! action, a press between them (design 1.4 §8, tests E6-1 to E6-7), and
//! a page of 10,000 leaves none of it runs (M1). A toast's clock starts
//! in the Build that shows it: a keyed toast replaced in every frame shows
//! one life from the last, in four states, and toasts queued behind sticky
//! ones each show one (design F-1098). A keyed toast replaced between the
//! press and the release of one of its keys keeps its card and keys.

use std::cell::Cell;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{Button as Pointer, Event, Handled, Input, Modifiers, Pending, Point, Stamp};
use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::overlay::Edge;
use kui_core::phase::{
    Action, ActionCx, Body, Config, EventCx, MeasureCx, PaintCx, Phases, PlaceCx, Rd, StateId,
    TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::probe::FEEL;
use kui_widgets::{
    AppRoot, Button, Component, Part, Popup, PopupState, Spacer, TOAST_AFTER_HOVER, TOAST_LIFE,
    TOAST_LIFE_WITH_ACTION, TOAST_PLACES, TOAST_WAITING, Text, Themed, Toast, ToastHost, ToastId,
    Toasts, Ui, Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

const STYLE: StyleId = StyleId::at(0);
/// A large one, which [`Page::large`] puts in its place.
const LARGE: StyleId = StyleId::at(1);

/// The widgets catalog's kinds this test finds nodes by.
const BUTTON: NodeKind = NodeKind::new(1);
const GLYPH_KEY: NodeKind = NodeKind::new(39);
const TOAST_HOST: NodeKind = NodeKind::new(48);
const TOAST: NodeKind = NodeKind::new(49);

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// A toast's action: which one was pressed.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Msg(u32);

kui_core::state! {
    struct Page {
        toasts: Local<Toasts<Msg>>,
        /// A sheet over the page and its toasts.
        sheet: Local<PopupState>,
        /// The toasts' text is in the large style.
        large: Local<bool>,
        /// Presses that reached the page.
        presses: Local<u32>,
        /// The actions heard, in order.
        heard: Local<Vec<u32>>,
    }
}

fn on_msg(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), msg: Msg) {
    let _ = cx.update(st, |page, marks| {
        page.heard.edit(marks, |heard| heard.push(msg.0));
    });
}

/// The page under the toasts: the whole window, counting the presses that
/// reach it.
#[derive(PartialEq)]
struct Floor(StateId<Page>);

struct FloorBody;

impl Body for FloorBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(600.0, 400.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if !matches!(event, Event::Down { .. }) {
            return Handled::No;
        }
        let Some(&Themed {
            widget: Floor(st), ..
        }) = cx.props::<Themed<Floor>>()
        else {
            return Handled::No;
        };
        let _ = cx.update(st, |page, marks| page.presses.edit(marks, |n| *n += 1));
        Handled::Yes
    }
}

impl Widget for Floor {
    type Body = FloorBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(2))
        }
    }

    fn make() -> FloorBody {
        FloorBody
    }
}

thread_local! {
    /// The page's leaves' Measures and Places on this test's thread.
    static DOT_RUNS: Cell<u32> = const { Cell::new(0) };
    /// Their Paints.
    static DOT_PAINTS: Cell<u32> = const { Cell::new(0) };
    /// The page's view's Builds.
    static VIEW_BUILDS: Cell<u32> = const { Cell::new(0) };
}

fn count(counter: &'static std::thread::LocalKey<Cell<u32>>) {
    counter.with(|n| n.set(n.get() + 1));
}

fn counted(counter: &'static std::thread::LocalKey<Cell<u32>>) -> u32 {
    counter.with(Cell::get)
}

/// A 4x4 leaf of the page, counting its lanes.
#[derive(PartialEq)]
struct Dot;

struct DotBody;

impl Body for DotBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        count(&DOT_RUNS);
        cx.constraints().constrain(Size::new(4.0, 4.0))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, _cx: &mut PlaceCx<'_>) {
        count(&DOT_RUNS);
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        count(&DOT_PAINTS);
    }
}

impl Widget for Dot {
    type Body = DotBody;

    fn make() -> DotBody {
        DotBody
    }
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    /// The page's leaves.
    dots: u32,
    /// The toasts' corner.
    corner: Edge,
    /// An action key on the page, as a toast labels it.
    key: bool,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        count(&VIEW_BUILDS);
        let st = self.st;
        let sheet = *ui.read(&ui.state(st).sheet);
        let style = if *ui.read(&ui.state(st).large) {
            LARGE
        } else {
            STYLE
        };
        ui.stack().show(|ui| {
            ui.column().show(|ui| {
                for dot in 0..self.dots {
                    ui.keyed(u64::from(dot), |ui| {
                        ui.add(Dot);
                    });
                }
                if self.key {
                    ui.row().show(|ui| {
                        ui.add(Button::labeled("Undo", style, Action::on(st, |_, _| {})));
                    });
                }
            });
            ui.add(Floor(st));
            let on_msg = Action::new(st, (), on_msg);
            ui.add(ToastHost::new(Page::toasts(st), on_msg, style).corner(self.corner));
        });
        let closed = PopupState::closer(Page::sheet(st));
        ui.popup(&sheet, Popup::sheet(closed)).show(|ui| {
            ui.add(Spacer::fixed(Size::new(100.0, 100.0)));
        });
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    t0: Instant,
    /// The last dispatch's time.
    now: Instant,
    /// Frames run since the last [`Self::take`].
    frames: u32,
    /// The host's wakes with no input since the last [`Self::take`]: a
    /// dispatch the window asked for, now or at its next deadline.
    wakes: u32,
    /// The window is covered: its host asks for no wake.
    covered: bool,
    /// The pointer, once it moved.
    at: Point,
    /// The toasts' corner.
    corner: Edge,
}

impl Window {
    fn new() -> Self {
        Self::with(0, Edge::BottomRight)
    }

    /// Over a page of `dots` leaves, the toasts in `corner`.
    fn with(dots: u32, corner: Edge) -> Self {
        Self::made(dots, corner, false)
    }

    /// With an action key on the page, as a toast labels it.
    fn with_key() -> Self {
        Self::made(0, Edge::BottomRight, true)
    }

    fn made(dots: u32, corner: Edge, key: bool) -> Self {
        let mut styles = DeclaredStyles::new();
        for (id, size) in [(STYLE, 12.0), (LARGE, 26.0)] {
            let style = styles.declare(&TextStyle::default().font_size(size).max_lines(1));
            assert_eq!(style, id);
        }
        let config = Config {
            text: Some(TextConfig::new(library(), styles)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(600, 400, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                toasts: cx.local(Toasts::new()),
                sheet: cx.local(PopupState::new()),
                large: cx.local(false),
                presses: cx.local(0),
                heard: cx.local(Vec::new()),
            });
            (themes, st)
        };
        let t0 = Instant::now();
        let mut window = Self {
            phases: unrooted.root(AppRoot::new(
                themes,
                View {
                    st,
                    dots,
                    corner,
                    key,
                },
            )),
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            st,
            t0,
            now: t0,
            frames: 0,
            wakes: 0,
            covered: false,
            at: Point::new(10.0, 10.0),
            corner,
        };
        window.run(0);
        assert!(!window.phases.wants_frame(), "the window opens settled");
        window.take();
        window
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    /// A dispatch at `now` (what waits, and the deadlines due), then the
    /// frames it asked for, each with its re-test, as a window runs them.
    fn run_at(&mut self, now: Instant) {
        assert!(now >= self.now, "time runs forward");
        self.now = now;
        self.phases.dispatch(&mut self.pending, now);
        for _ in 0..8 {
            if !self.phases.wants_frame() {
                break;
            }
            self.phases.frame(false, &mut self.delta);
            self.delta.reset();
            self.frames += 1;
            self.phases.rehover(now);
            self.phases.dispatch(&mut self.pending, now);
        }
    }

    fn run(&mut self, ms: u64) {
        self.run_at(self.at(ms));
    }

    /// The host's wakes up to `ms`, with no input: at once while the
    /// window asks for work, else at its next deadline; none while
    /// covered.
    fn idle(&mut self, ms: u64) {
        let until = self.at(ms);
        let mut same = 0;
        while !self.covered {
            let next = if self.phases.wants_frame() {
                self.now
            } else {
                match self.phases.next_deadline() {
                    Some(at) => at.max(self.now),
                    None => break,
                }
            };
            if next > until {
                break;
            }
            same = if next == self.now { same + 1 } else { 0 };
            assert!(same < 16, "the window keeps asking at one time");
            self.wakes += 1;
            self.run_at(next);
        }
        if until > self.now {
            self.now = until;
        }
    }

    /// The frames and wakes since the last call.
    fn take(&mut self) -> (u32, u32) {
        (
            std::mem::take(&mut self.wakes),
            std::mem::take(&mut self.frames),
        )
    }

    /// A write to the page at `ms`, as a reducer's: no input.
    fn write(&mut self, ms: u64, write: impl FnOnce(&mut Page, &mut kui_core::phase::Marks)) {
        let st = self.st;
        self.phases.lease().update(st, write);
        self.run(ms);
    }

    /// `toast` pushed at `ms`, as a background result's reducer pushes it.
    fn push(&mut self, toast: Toast<Msg>, ms: u64) -> ToastId {
        let mut id = None;
        self.write(ms, |page, marks| {
            id = Some(page.toasts.edit(marks, |toasts| toasts.push(toast)));
        });
        id.expect("pushed")
    }

    fn page<R>(&mut self, read: impl FnOnce(&Page, &kui_core::phase::Lease<'_>) -> R) -> R {
        let lease = self.phases.lease();
        read(lease.state(self.st).expect("the page"), &lease)
    }

    fn toasts(&mut self) -> Toasts<Msg> {
        self.page(|page, lease| page.toasts.get(lease).clone())
    }

    /// The toasts shown: each place's id.
    fn shown(&mut self) -> Vec<(usize, ToastId)> {
        let toasts = self.toasts();
        toasts.shown().map(|(place, id, _)| (place, id)).collect()
    }

    fn presses(&mut self) -> u32 {
        self.page(|page, lease| *page.presses.get(lease))
    }

    fn heard(&mut self) -> Vec<u32> {
        self.page(|page, lease| page.heard.get(lease).clone())
    }

    /// The table root above `node`.
    fn root_of(&self, mut node: NodeId) -> NodeId {
        let nodes = self.phases.nodes();
        while let Some(parent) = nodes.node(node).and_then(|n| n.parent()) {
            node = parent;
        }
        node
    }

    /// The cards of the open stack, by place: the nearest the corner first
    /// (the lowest, or the highest at a top corner). Empty when no stack is
    /// open.
    fn cards(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut cards: Vec<(f32, NodeId)> = (0..NODES)
            .filter_map(|index| nodes.id_at(index))
            .filter(|&node| nodes.node(node).is_some_and(|n| n.kind() == TOAST))
            .filter(|&node| {
                let root = self.root_of(node);
                nodes
                    .node(root)
                    .is_some_and(|n| !n.flags().contains(NodeFlags::INERT))
            })
            .map(|node| (self.rect(node)[1], node))
            .collect();
        cards.sort_by(|a, b| b.0.total_cmp(&a.0));
        if matches!(self.corner, Edge::Top | Edge::TopLeft | Edge::TopRight) {
            cards.reverse();
        }
        let cards: Vec<NodeId> = cards.into_iter().map(|(_, node)| node).collect();
        assert!(
            cards.is_empty() || cards.len() == TOAST_PLACES,
            "every place has a card"
        );
        cards
    }

    /// The card in `place`.
    fn card(&self, place: usize) -> NodeId {
        self.cards()[place]
    }

    /// `node`'s rectangle in the window: in a pop-up, from where it was
    /// placed.
    fn rect(&self, node: NodeId) -> [f32; 4] {
        let [x, y, w, h] = self.phases.abs_rect(node).expect("laid out");
        let at = self.phases.popup_placed(self.root_of(node));
        let (dx, dy) = at.map_or((0.0, 0.0), |placed| (placed.at.x, placed.at.y));
        [x + dx, y + dy, w, h]
    }

    /// The page's action key.
    fn page_key(&self) -> NodeId {
        let nodes = self.phases.nodes();
        (0..NODES)
            .filter_map(|index| nodes.id_at(index))
            .filter(|&node| nodes.node(node).is_some_and(|n| n.kind() == BUTTON))
            .find(|&node| self.root_of(node) == self.phases.root())
            .expect("a key on the page")
    }

    /// The first node of `kind` in the card in `place`.
    fn in_card(&self, place: usize, kind: NodeKind) -> NodeId {
        let nodes = self.phases.nodes();
        let mut tree = nodes.preorder(self.card(place)).expect("mounted");
        tree.find(|&node| nodes.node(node).is_some_and(|n| n.kind() == kind))
            .expect("in the card")
    }

    fn middle(&self, node: NodeId) -> Point {
        let [x, y, w, h] = self.rect(node);
        Point::new(x + w / 2.0, y + h / 2.0)
    }

    /// The pointer moves to `point` at `ms`.
    fn move_at(&mut self, point: Point, ms: u64) {
        self.at = point;
        let stamp = Stamp::at(self.at(ms));
        self.pending.push(Input::Move { at: point, stamp });
        self.run(ms);
    }

    /// The pointer moves off the toasts, to the window's top left.
    fn move_off(&mut self, ms: u64) {
        self.move_at(Point::new(10.0, 10.0), ms);
    }

    fn queue_click(&mut self, at: Point, ms: u64) {
        let stamp = Stamp::at(self.at(ms));
        let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
        self.pending.push(Input::Move { at, stamp });
        self.pending.push(Input::Down {
            button,
            at,
            modifiers,
            stamp,
        });
        self.pending.push(Input::Up {
            button,
            at,
            modifiers,
            stamp,
        });
        self.at = at;
    }

    /// A click at `at` at `ms`.
    fn click(&mut self, at: Point, ms: u64) {
        self.queue_click(at, ms);
        self.run(ms);
    }

    /// The primary button goes down at `at` at `ms`, and stays down.
    fn press(&mut self, at: Point, ms: u64) {
        let stamp = Stamp::at(self.at(ms));
        self.pending.push(Input::Move { at, stamp });
        self.pending.push(Input::Down {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        });
        self.at = at;
        self.run(ms);
    }

    /// The primary button comes up where the pointer is, at `ms`, in the
    /// next dispatch.
    fn queue_release(&mut self, ms: u64) {
        let stamp = Stamp::at(self.at(ms));
        self.pending.push(Input::Up {
            button: Pointer::Primary,
            at: self.at,
            modifiers: Modifiers::NONE,
            stamp,
        });
    }

    /// The primary button comes up where the pointer is, at `ms`.
    fn release(&mut self, ms: u64) {
        self.queue_release(ms);
        self.run(ms);
    }

    /// Every one of the window's eight deadlines held by a node of the
    /// page other than the host, due an hour on: the host's arms are
    /// refused. The nodes.
    fn hold_every_deadline(&mut self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let page: Vec<NodeId> = (0..NODES)
            .filter_map(|index| nodes.id_at(index))
            .filter(|&node| nodes.node(node).is_some_and(|n| n.kind() != TOAST_HOST))
            .filter(|&node| self.phases.popup_placed(self.root_of(node)).is_none())
            .take(8)
            .collect();
        assert_eq!(page.len(), 8, "eight nodes in the page");
        let due = self.at(3_600_000);
        let mut lease = self.phases.lease();
        for &node in &page {
            assert!(lease.arm_deadline(node, Some(due)), "a free deadline");
        }
        page
    }
}

/// splitmix64: the random run's draws.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A text made at run time.
fn owned(text: String) -> Text {
    Text::from(ByPtr::new(Arc::<str>::from(text)))
}

/// The node table's indices a search scans: past a page of 10,000 leaves.
const NODES: u32 = 1 << 15;

const fn ms(life: Duration) -> u64 {
    life.as_millis() as u64
}

/// E6-1 (M8): a toast pushed by a background result, with no input after
/// it, shows in the bottom right corner, the place nearest it, and ends at
/// its life's end, on one wake; then the window idles.
#[test]
fn a_background_push_ends_on_time_with_no_input() {
    let mut w = Window::new();
    let id = w.push(Toast::new("Saved"), 1_000);
    assert_eq!(w.shown(), [(0, id)]);
    let [x, y, width, height] = w.rect(w.card(0));
    let (right, bottom) = (600.0 - (x + width), 400.0 - (y + height));
    assert!(
        (right - bottom).abs() < 0.01 && right > 0.0 && right <= 16.0,
        "the bottom right corner, the feel's margin in: {:?}",
        [x, y, width, height]
    );
    w.take();
    w.idle(1_000 + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, id)], "shown for its whole life");
    assert_eq!(w.take(), (0, 0), "nothing runs while it shows");
    w.idle(1_000 + ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "gone at its life's end");
    let (wakes, frames) = w.take();
    assert_eq!(wakes, 1, "one wake for its end");
    assert!(frames > 0, "the stack's exit");
    w.idle(600_000);
    assert_eq!(w.take(), (0, 0), "then the window idles");
    assert!(w.cards().is_empty());
}

/// E6-2: the pointer over any toast stops every clock; after it leaves,
/// each has what it had left, at least two seconds.
#[test]
fn the_pointer_over_a_toast_stops_every_clock() {
    let mut w = Window::new();
    let a = w.push(Toast::new("a"), 0);
    let b = w.push(Toast::new("b"), 2_500);
    assert_eq!(w.shown(), [(0, a), (1, b)]);
    // a has 500 ms left, b 3 s: the pointer rests on b.
    let on_b = w.middle(w.card(1));
    w.move_at(on_b, 4_500);
    w.take();
    w.idle(60_000);
    assert_eq!(
        w.shown(),
        [(0, a), (1, b)],
        "no clock runs under the pointer"
    );
    assert_eq!(w.take(), (0, 0), "and nothing wakes");
    w.move_off(60_000);
    let end_a = 60_000 + ms(TOAST_AFTER_HOVER);
    w.idle(end_a - 1);
    assert_eq!(w.shown(), [(0, a), (1, b)]);
    w.idle(end_a);
    assert_eq!(w.shown(), [(1, b)], "at least two seconds after the leave");
    w.idle(63_000 - 1);
    assert_eq!(w.shown(), [(1, b)]);
    w.idle(63_000);
    assert!(w.shown().is_empty(), "what it had left");
}

/// E6-3 (M10): a covered window wakes for none of its toasts; a toast
/// whose life ended while the window was covered at any moment of it
/// lives a whole life again from the show.
#[test]
fn a_covered_window_wakes_for_none_and_shows_each_toast_a_whole_life() {
    let mut w = Window::new();
    let a = w.push(Toast::new("a"), 0);
    let b = w.push(Toast::new("b").action("Undo", Msg(1)), 0);
    let c = w.push(Toast::new("c"), 0);
    w.phases.set_occluded(true);
    w.covered = true;
    w.run(1_000);
    w.take();
    // 600 refreshes at 60 Hz: the window has nothing to do.
    for refresh in 1..=600 {
        let at = 1_000 + refresh * 1_000 / 60;
        w.idle(at);
        assert!(!w.phases.wants_frame(), "no work at refresh {refresh}");
    }
    // A dispatch while covered (an input's) ends no toast either.
    w.run(19_000);
    assert_eq!(w.take(), (0, 0), "no wake, no frame");
    assert_eq!(w.shown().len(), 3, "no life ends while covered");
    w.phases.set_occluded(false);
    w.covered = false;
    w.run(20_000);
    assert_eq!(w.shown(), [(0, a), (1, b), (2, c)], "seen after the show");
    w.idle(20_000 + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown().len(), 3, "each for a whole life");
    w.idle(20_000 + ms(TOAST_LIFE));
    assert_eq!(w.shown(), [(1, b)]);
    w.idle(20_000 + ms(TOAST_LIFE_WITH_ACTION));
    assert!(w.shown().is_empty());

    // Covered for a moment of its life only: a whole life again at its end.
    let brief = w.push(Toast::new("brief"), 40_000);
    w.phases.set_occluded(true);
    w.run(41_000);
    w.phases.set_occluded(false);
    w.run(42_000);
    w.idle(40_000 + ms(TOAST_LIFE));
    assert_eq!(w.shown(), [(0, brief)], "covered at one moment of its life");
    w.idle(40_000 + 2 * ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, brief)]);
    w.idle(40_000 + 2 * ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "then it goes");
}

/// E6-4: a fourth toast waits and takes the first free place; no shown
/// toast moves by a pixel, nor is its card mounted again, over 1,000
/// random pushes, keyed pushes, ends and closes.
#[test]
fn no_shown_toast_moves_and_a_fourth_waits() {
    let mut w = Window::new();
    let ids: Vec<ToastId> = (0..4)
        .map(|n| w.push(Toast::new(owned(format!("t{n}"))).stay(), 0))
        .collect();
    assert_eq!(w.shown(), [(0, ids[0]), (1, ids[1]), (2, ids[2])]);
    assert_eq!(w.toasts().waiting(), 1, "a fourth waits");
    let places: Vec<[f32; 4]> = w.cards().into_iter().map(|card| w.rect(card)).collect();
    assert!(
        places.windows(2).all(|p| p[1][1] + p[1][3] < p[0][1]),
        "the places stand one above the other: {places:?}"
    );
    let kept = [w.card(0), w.card(2)];
    w.write(10, |page, marks| {
        page.toasts.edit(marks, |toasts| toasts.remove(ids[1]));
    });
    assert_eq!(
        w.shown(),
        [(0, ids[0]), (1, ids[3]), (2, ids[2])],
        "the fourth takes the freed place"
    );
    assert_eq!([w.card(0), w.card(2)], kept, "the others stay mounted");

    let mut rng = Rng(0x0e64);
    let mut now = 100;
    let mut pushed = 0_u32;
    let mut was: Vec<(usize, ToastId, NodeId)> = Vec::new();
    for step in 0..1_000 {
        match rng.below(10) {
            0..=4 => {
                pushed += 1;
                let mut toast = Toast::new(owned(format!("p{pushed}")));
                if rng.below(3) == 0 {
                    toast = toast.key(rng.below(4));
                }
                if rng.below(3) == 0 {
                    toast = toast.action("Undo", Msg(pushed));
                }
                let full = w.shown().len() == TOAST_PLACES;
                let waiting = w.toasts().waiting();
                let keyed = toast.key_of().is_some();
                let id = w.push(toast, now);
                if full && !keyed {
                    assert_eq!(
                        w.toasts().waiting(),
                        (waiting + 1).min(TOAST_WAITING),
                        "a toast past the places waits"
                    );
                }
                // Past a full queue the oldest waiting toast without an
                // action goes, which may be this one.
                if !full || waiting < TOAST_WAITING {
                    assert!(w.toasts().get(id).is_some(), "pushed");
                }
            }
            5 | 6 => {
                let shown = w.shown();
                if !shown.is_empty() {
                    let (_, id) = shown[rng.below(shown.len() as u64) as usize];
                    w.write(now, |page, marks| {
                        page.toasts.edit(marks, |toasts| toasts.remove(id));
                    });
                }
            }
            _ => {
                now += rng.below(6_000);
                w.idle(now);
            }
        }
        now += 1;
        let cards = w.cards();
        let shown = w.shown();
        assert!(w.toasts().waiting() <= TOAST_WAITING);
        let is: Vec<(usize, ToastId, NodeId)> = shown
            .iter()
            .map(|&(place, id)| (place, id, cards[place]))
            .collect();
        for &(place, id, card) in &was {
            if let Some(&(now_place, _, now_card)) = is.iter().find(|e| e.1 == id) {
                assert_eq!(now_place, place, "step {step}: toast {id:?} moved");
                assert_eq!(now_card, card, "step {step}: toast {id:?} mounted again");
            }
        }
        for (place, &card) in cards.iter().enumerate() {
            assert_eq!(
                w.rect(card),
                places[place],
                "step {step}: place {place} moved"
            );
            let pointer = w.phases.nodes().node(card).map(|n| n.flags());
            let full = shown.iter().any(|&(at, _)| at == place);
            assert_eq!(
                pointer.is_some_and(|f| f.contains(NodeFlags::POINTER)),
                full,
                "step {step}: only a toast's card takes the pointer"
            );
        }
        was = is;
    }
    assert!(w.toasts().dropped() > 0, "the run filled the queue");
}

/// E6-5 (M8): three toasts under a sheet for ten minutes cost one wake
/// (the first end, which waits for the sheet) and no frame; once the sheet
/// is gone each lives a whole life again, and they go on one wake.
#[test]
fn under_a_sheet_the_toasts_wait_with_one_wake_and_no_frame() {
    let mut w = Window::new();
    let a = w.push(Toast::new("a"), 0);
    let b = w.push(Toast::new("b"), 1_000);
    let c = w.push(Toast::new("c"), 2_000);
    w.write(3_000, |page, marks| {
        page.sheet.edit(marks, PopupState::open)
    });
    w.idle(3_100);
    w.take();
    w.idle(3_000 + 600_000);
    assert_eq!(w.take(), (1, 0), "one wake, no frame, in ten minutes");
    assert_eq!(w.shown(), [(0, a), (1, b), (2, c)], "none ends under it");
    w.write(603_000, |page, marks| {
        page.sheet.edit(marks, PopupState::close)
    });
    w.idle(603_000);
    assert_eq!(w.shown().len(), 3, "seen after the sheet");
    w.take();
    w.idle(603_000 + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown().len(), 3, "a whole life after the sheet");
    assert_eq!(w.take(), (0, 0));
    w.idle(603_000 + ms(TOAST_LIFE));
    assert!(w.shown().is_empty());
    assert_eq!(w.take().0, 1, "all three on one wake");
}

/// E6-6: the action sends its message once and removes its own toast,
/// found by id: a second click in the same dispatch, which reaches its
/// card before the frame takes it, does nothing, though the list changed
/// and another toast now holds that place. A toast closed by its own key
/// goes from under the pointer with no `Leave`: the others' clocks run on.
#[test]
fn the_action_fires_once_and_removes_its_own_toast() {
    let mut w = Window::new();
    let a = w.push(Toast::new("a").action("Undo", Msg(1)), 0);
    let b = w.push(Toast::new("b").action("Undo", Msg(2)), 0);
    let c = w.push(Toast::new("c"), 0);
    let fourth = w.push(Toast::new("fourth").action("Undo", Msg(4)), 0);
    assert_eq!(w.shown(), [(0, a), (1, b), (2, c)]);
    let undo = w.middle(w.in_card(1, BUTTON));
    w.queue_click(undo, 1_000);
    w.queue_click(undo, 1_000);
    w.run(1_000);
    assert_eq!(w.heard(), [2], "once");
    assert_eq!(
        w.shown(),
        [(0, a), (1, fourth), (2, c)],
        "its own toast only"
    );
    // The pointer rests on fourth, which took b's place: every clock stops.
    let close = w.middle(w.in_card(2, GLYPH_KEY));
    w.click(close, 2_000);
    assert_eq!(w.shown(), [(0, a), (1, fourth)], "the close key");
    assert_eq!(w.heard(), [2], "sends nothing");
    // a ran 1 s, fourth none: each has the rest from the close.
    w.idle(2_000 + ms(TOAST_LIFE_WITH_ACTION) - 1_001);
    assert_eq!(w.shown(), [(0, a), (1, fourth)]);
    w.idle(2_000 + ms(TOAST_LIFE_WITH_ACTION) - 1_000);
    assert_eq!(w.shown(), [(1, fourth)], "the clocks run once it is gone");
    w.idle(2_000 + ms(TOAST_LIFE_WITH_ACTION));
    assert!(w.shown().is_empty());
}

/// A keyed toast replaced between the press and the release of its action
/// key ("2 of 3 copied" with a Cancel, updated in every frame) keeps its
/// card and keys: the release acts on the toast shown then, once, and
/// closes it. The card is the same node through the replacement. The two
/// labels are made apart: they read the same, which is what counts.
#[test]
fn a_keyed_toast_replaced_mid_press_keeps_its_action_key() {
    let mut w = Window::new();
    let cancel = || owned("Cancel".to_owned());
    let first = w.push(
        Toast::new("1 of 3 copied").key(7).action(cancel(), Msg(1)),
        0,
    );
    assert_eq!(w.shown(), [(0, first)]);
    let (card, key) = (w.card(0), w.in_card(0, BUTTON));
    w.press(w.middle(key), 100);
    let second = w.push(
        Toast::new("2 of 3 copied").key(7).action(cancel(), Msg(2)),
        120,
    );
    assert_eq!(w.shown(), [(0, second)], "replaced in its place");
    let kept = (w.card(0) == card, w.in_card(0, BUTTON) == key);
    w.release(140);
    assert_eq!(w.heard(), [2], "the current toast's action, once");
    assert!(w.shown().is_empty(), "and it closes");
    assert_eq!(kept, (true, true), "the same card and key throughout");
}

/// A card stands as high as its action key and its padding, the key as high
/// as the same key on the page, and every place, empty or not, with an
/// action or without, as high as the others: in a small text style, and in
/// a large one the host changes to while toasts show.
#[test]
fn a_toast_card_is_as_high_as_its_action_key_in_any_style() {
    let mut w = Window::with_key();
    let with = w.push(Toast::new("Saved").action("Undo", Msg(1)), 0);
    let without = w.push(Toast::new("Copied"), 0);
    assert_eq!(w.shown(), [(0, with), (1, without)]);
    let mut seen = Vec::new();
    for (large, ms) in [(false, 10), (true, 20), (false, 30)] {
        w.write(ms, |page, marks| {
            page.large.set(marks, large);
        });
        let [.., page] = w.rect(w.page_key());
        let [_, cy, _, ch] = w.rect(w.card(0));
        let [_, ky, _, kh] = w.rect(w.in_card(0, BUTTON));
        assert_eq!(kh, page, "large {large}: the action key keeps its height");
        let (above, below) = (ky - cy, cy + ch - (ky + kh));
        let padding = FEEL.layout(Part::POPOVER).insets;
        assert_eq!(
            (above, below),
            (padding.top, padding.bottom),
            "large {large}"
        );
        let heights: Vec<f32> = (0..TOAST_PLACES).map(|p| w.rect(w.card(p))[3]).collect();
        assert_eq!(
            heights, [ch; TOAST_PLACES],
            "large {large}: every place as high"
        );
        seen.push(ch);
    }
    assert!(
        seen[1] > seen[0] + 5.0,
        "the large style's card is taller: {seen:?}"
    );
    assert_eq!(seen[2], seen[0], "and back");
}

/// The same for the close key, which every toast has: the release closes
/// the toast shown then and sends nothing.
#[test]
fn a_keyed_toast_replaced_mid_press_keeps_its_close_key() {
    let mut w = Window::new();
    w.push(Toast::new("1 of 3 copied").key(7), 0);
    let key = w.in_card(0, GLYPH_KEY);
    w.press(w.middle(key), 100);
    let second = w.push(Toast::new("2 of 3 copied").key(7), 120);
    assert_eq!(w.shown(), [(0, second)], "replaced in its place");
    let kept = w.in_card(0, GLYPH_KEY) == key;
    w.release(140);
    assert!(w.shown().is_empty(), "the release closes it");
    assert!(w.heard().is_empty(), "and sends nothing");
    assert!(kept, "the same key throughout");
}

/// A toast that goes between the press and the release of its action key
/// takes its card with it: the toast that takes its place gets a card of
/// its own, and the release fires nothing on it.
#[test]
fn a_press_on_a_toast_that_goes_fires_nothing_on_the_next_one() {
    let mut w = Window::new();
    let a = w.push(Toast::new("a").action("Undo", Msg(1)).stay(), 0);
    for n in 0..TOAST_PLACES as u32 {
        w.push(Toast::new("b").action("Undo", Msg(2 + n)).stay(), 0);
    }
    assert_eq!(w.toasts().waiting(), 1, "one waits");
    let card = w.card(0);
    w.press(w.middle(w.in_card(0, BUTTON)), 100);
    w.write(120, |page, marks| {
        page.toasts.edit(marks, |toasts| toasts.remove(a));
    });
    let (place, next) = w.shown()[0];
    assert!(place == 0 && next != a, "the waiting one took its place");
    let own = w.card(0) != card;
    w.release(140);
    assert!(w.heard().is_empty(), "nothing fires");
    assert_eq!(w.shown()[0], (0, next), "it stays");
    assert!(own, "a card of its own");
}

/// A keyed toast replaced mid-press by one whose action says something
/// else ("299 of 300 copied" with a Cancel, then "300 copied" with an
/// Undo) comes with keys of its own: the release fires neither action.
#[test]
fn a_keyed_toast_replaced_mid_press_by_another_action_fires_nothing() {
    let mut w = Window::new();
    w.push(
        Toast::new("299 of 300 copied")
            .key(7)
            .action("Cancel", Msg(1)),
        0,
    );
    let card = w.card(0);
    w.press(w.middle(w.in_card(0, BUTTON)), 100);
    let done = w.push(Toast::new("300 copied").key(7).action("Undo", Msg(2)), 120);
    assert_eq!(w.shown(), [(0, done)], "replaced in its place");
    let own = w.card(0) != card;
    w.release(140);
    assert!(w.heard().is_empty(), "neither action fires");
    assert_eq!(w.shown(), [(0, done)], "and it stays");
    assert!(own, "a card of its own");
}

/// A release in the dispatch that follows a keyed replacement, before the
/// frame that shows it (a handler earlier in that dispatch replaced it),
/// acts on the replacement: a key names its card, which the replacement
/// kept, not the toast it was built for.
#[test]
fn a_release_before_the_frame_that_shows_a_replacement_acts_on_it() {
    let mut w = Window::new();
    w.push(
        Toast::new("1 of 3 copied").key(7).action("Cancel", Msg(1)),
        0,
    );
    w.press(w.middle(w.in_card(0, BUTTON)), 100);
    w.queue_release(120);
    w.push(
        Toast::new("2 of 3 copied").key(7).action("Cancel", Msg(2)),
        120,
    );
    assert_eq!(w.heard(), [2], "the replacement's action, once");
    assert!(w.shown().is_empty(), "and it closes");
}

/// E6-7: the stack's panel takes no press: a press between two toasts, or
/// on a free place, reaches the page; one on a toast's card stays there.
#[test]
fn a_press_between_toasts_reaches_the_page() {
    let mut w = Window::new();
    w.push(Toast::new("a").stay(), 0);
    w.push(Toast::new("b").stay(), 0);
    let ([x, y0, width, _], [_, y1, _, height1]) = (w.rect(w.card(0)), w.rect(w.card(1)));
    let gap = Point::new(x + width / 2.0, (y1 + height1 + y0) / 2.0);
    assert!(y1 + height1 < gap.y && gap.y < y0, "a gap between them");
    w.click(gap, 1_000);
    assert_eq!(w.presses(), 1, "between two toasts");
    let free = w.middle(w.card(2));
    w.click(free, 1_100);
    assert_eq!(w.presses(), 2, "on a free place");
    let edge = Point::new(x + 2.0, y0 + 2.0);
    w.click(edge, 1_200);
    assert_eq!(w.presses(), 2, "a toast's card keeps its press");
    assert_eq!(w.shown().len(), 2);
}

/// M1: a toast over a page of 10,000 leaves, pushed, hovered, left and
/// gone, runs none of the leaves (no Measure, Place or Paint) and not the
/// page's view.
#[test]
fn a_toast_over_a_page_of_10000_leaves_runs_none_of_them() {
    let mut w = Window::with(10_000, Edge::BottomRight);
    let (runs, paints, builds) = (
        counted(&DOT_RUNS),
        counted(&DOT_PAINTS),
        counted(&VIEW_BUILDS),
    );
    assert!(runs >= 10_000, "control: the leaves laid out at the open");
    let id = w.push(Toast::new("Saved").action("Undo", Msg(1)), 0);
    assert_eq!(w.shown(), [(0, id)]);
    let on = w.middle(w.card(0));
    w.move_at(on, 1_000);
    w.move_off(2_000);
    w.idle(60_000);
    assert!(w.shown().is_empty(), "gone");
    assert_eq!(counted(&DOT_RUNS), runs, "no leaf measured or placed");
    assert_eq!(counted(&DOT_PAINTS), paints, "no leaf painted");
    assert_eq!(counted(&VIEW_BUILDS), builds, "the page's view never built");
}

/// At a top corner the place nearest the corner is the highest: the
/// toasts stack downwards from it.
#[test]
fn a_top_corner_stacks_its_places_downwards() {
    let mut w = Window::with(0, Edge::TopLeft);
    let a = w.push(Toast::new("a"), 0);
    let b = w.push(Toast::new("b"), 0);
    assert_eq!(w.shown(), [(0, a), (1, b)]);
    let ([x0, y0, _, h0], [x1, y1, ..]) = (w.rect(w.card(0)), w.rect(w.card(1)));
    assert!(
        (x0 - y0).abs() < 0.01 && x0 > 0.0 && x0 <= 16.0,
        "the top left corner, the feel's margin in: {x0} {y0}"
    );
    assert!((x1 - x0).abs() < 0.01 && y1 > y0 + h0, "b below a");
}

/// A keyed toast replaced in each of 300 frames 20 ms apart from `from`
/// ("12 of 300 copied"), past a life's length: the last one's id and the
/// time it was pushed. Each push past the first runs one frame (asserted),
/// so an ask in each would be asks in frames in a row, which a debug build
/// stops past 8: the debug run catches an ask per push. A release build
/// (the floor runs this suite in both) has no such stop and checks the rest.
fn burst(w: &mut Window, from: u64) -> (ToastId, u64) {
    // Its card and close key, while a card shows (under a sheet none does).
    let keys = |w: &Window| {
        let shows = !w.cards().is_empty();
        shows.then(|| (w.card(0), w.in_card(0, GLYPH_KEY)))
    };
    let mut first = None;
    let mut last = None;
    for frame in 0..300_u64 {
        let text = owned(format!("{frame} of 300 copied"));
        w.take();
        last = Some(w.push(Toast::new(text).key(7), from + frame * 20));
        let (_, frames) = w.take();
        assert!(
            frame == 0 || frames == 1,
            "push {frame} ran {frames} frames"
        );
        assert_eq!(w.shown().len(), 1, "one toast, replaced in its place");
        if frame == 0 {
            first = Some(keys(w));
        }
    }
    assert_eq!(Some(keys(w)), first, "one card and close key throughout");
    (last.expect("pushed"), from + 299 * 20)
}

/// The 300-frame burst shows the last toast exactly one life from its
/// frame: no replacement asks for a call (each ends later than the end
/// armed), and the window wakes once for each armed end the burst passed
/// (about 9.98 s; the one at 5 s fell on a push) and once for the end.
#[test]
fn a_keyed_toast_replaced_in_every_frame_shows_one_life_from_the_last() {
    let mut w = Window::new();
    let (last, at) = burst(&mut w, 0);
    assert_eq!(w.shown(), [(0, last)]);
    w.take();
    w.idle(at + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, last)], "a whole life from its frame");
    w.idle(at + ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "and no more");
    assert_eq!(w.take().0, 2, "one empty wake, then the end");
}

/// The burst with the pointer resting on the toast: a stopped clock asks
/// for nothing. After the `Leave` it lives a whole life.
#[test]
fn a_keyed_toast_replaced_in_every_frame_under_the_pointer_keeps_showing() {
    let mut w = Window::new();
    w.push(Toast::new("0 copied").key(7), 0);
    let on = w.middle(w.card(0));
    w.move_at(on, 5);
    let (last, _) = burst(&mut w, 20);
    w.idle(60_000);
    assert_eq!(w.shown(), [(0, last)], "no clock runs under the pointer");
    w.move_off(60_000);
    w.idle(60_000 + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, last)], "a whole life after the leave");
    w.idle(60_000 + ms(TOAST_LIFE));
    assert!(w.shown().is_empty());
}

/// The burst under a sheet, the host waiting for it to go (an end passed
/// under it): a Build asks for nothing while the host waits. Once the
/// sheet is gone the last toast shows one life from its frame.
#[test]
fn a_keyed_toast_replaced_in_every_frame_under_a_sheet_shows_one_life() {
    let mut w = Window::new();
    w.write(0, |page, marks| page.sheet.edit(marks, PopupState::open));
    w.push(Toast::new("0 copied").key(7), 100);
    w.idle(100 + ms(TOAST_LIFE));
    assert_eq!(w.shown().len(), 1, "no life ends under the sheet");
    let (last, at) = burst(&mut w, 6_000);
    w.write(at + 20, |page, marks| {
        page.sheet.edit(marks, PopupState::close)
    });
    w.idle(at + 20);
    assert_eq!(w.shown(), [(0, last)], "seen after the sheet");
    w.idle(at + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, last)], "a whole life from its frame");
    w.idle(at + ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "and no more");
}

/// The burst with every deadline held by the page: the host's arm is
/// refused and the instant tried stays recorded, so a replacement asks
/// only once that instant has passed. The toast waits for the host's next
/// dispatch; a deadline freed, the pointer's visit arms it again.
#[test]
fn a_keyed_toast_replaced_in_every_frame_with_every_deadline_held_waits() {
    let mut w = Window::with(8, Edge::BottomRight);
    let held = w.hold_every_deadline();
    let full = w.phases.deadlines_full();
    let (last, _) = burst(&mut w, 0);
    assert!(
        w.phases.deadlines_full() > full,
        "the host's arm was refused"
    );
    w.idle(60_000);
    assert_eq!(
        w.shown(),
        [(0, last)],
        "it waits for the host's next dispatch"
    );
    assert!(w.phases.lease().arm_deadline(held[0], None), "a cancel");
    let on = w.middle(w.card(0));
    w.move_at(on, 60_000);
    w.move_off(61_000);
    w.idle(61_000 + ms(TOAST_AFTER_HOVER) - 1);
    assert_eq!(
        w.shown(),
        [(0, last)],
        "what it had left, two seconds at least"
    );
    w.idle(61_000 + ms(TOAST_AFTER_HOVER));
    assert!(w.shown().is_empty(), "then it goes");
}

/// A sticky keyed toast replaced in every frame asks for nothing: it has
/// no clock to start.
#[test]
fn a_sticky_keyed_toast_replaced_in_every_frame_stays() {
    let mut w = Window::new();
    for frame in 0..30_u64 {
        let text = owned(format!("{frame} of 30 copied"));
        w.push(Toast::new(text).key(7).stay(), frame * 10);
    }
    w.idle(600_000);
    assert_eq!(w.shown().len(), 1, "it stays");
    assert_eq!(w.take().0, 0, "and wakes for nothing");
}

/// Two sticky toasts and thirteen timed ones queued behind them (eight in
/// one write, then one more at each of the first five ends, in the end's
/// own dispatch), under a driver that builds frames only on demand: each
/// timed toast takes the third place as the one before it ends, its end
/// armed at that handler, and shows exactly one life. Its Build asks for
/// nothing, so no node asks in nine frames in a row (a debug build stops
/// there; the release run checks the lives alone): each end runs one frame.
#[test]
fn timed_toasts_queued_behind_two_sticky_ones_each_show_one_life() {
    let mut w = Window::new();
    w.push(Toast::new("sticky 0").stay(), 0);
    w.push(Toast::new("sticky 1").stay(), 0);
    let timed = |n: usize| Toast::new(owned(format!("t{n}")));
    let mut ids = Vec::new();
    w.write(100, |page, marks| {
        page.toasts.edit(marks, |toasts| {
            ids.extend((0..8).map(|n| toasts.push(timed(n))));
        });
    });
    assert_eq!(w.toasts().waiting(), 7, "one shows, seven wait");
    let mut n = 0;
    while n < ids.len() {
        let (id, end) = (ids[n], 100 + (n as u64 + 1) * ms(TOAST_LIFE));
        assert_eq!(w.shown()[2], (2, id), "t{n} in the third place");
        w.idle(end - 1);
        assert_eq!(w.shown()[2], (2, id), "t{n} for its whole life");
        w.take();
        if n < 5 {
            let more = ids.len();
            w.write(end, |page, marks| {
                ids.push(page.toasts.edit(marks, |toasts| toasts.push(timed(more))));
            });
        } else {
            w.idle(end);
        }
        let (_, frames) = w.take();
        assert_eq!(frames, 1, "t{n}'s end runs one frame");
        assert!(!w.shown().contains(&(2, id)), "t{n} gone at its end");
        n += 1;
    }
    assert_eq!(ids.len(), 13);
    assert_eq!(w.shown().len(), 2, "the sticky ones stay");
}

/// Every deadline held when a toast comes: its end is refused and kept as
/// asked for. Past that instant the next toast's Build asks again, and once
/// a deadline is free the late end goes and the next end is armed.
#[test]
fn a_refused_end_is_asked_again_once_it_has_passed() {
    let mut w = Window::with(8, Edge::BottomRight);
    let held = w.hold_every_deadline();
    let a = w.push(Toast::new("a"), 0);
    w.idle(60_000);
    assert_eq!(w.shown(), [(0, a)], "no deadline: it waits");
    assert!(w.phases.lease().arm_deadline(held[0], None), "a cancel");
    let b = w.push(Toast::new("b"), 60_000);
    assert_eq!(
        w.shown(),
        [(1, b)],
        "past its refused end: gone at the call"
    );
    w.idle(60_000 + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(1, b)]);
    w.idle(60_000 + ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "the next end armed");
}

/// A driver that builds while the window is covered: a toast whose clock
/// started under the cover and whose end has passed at a call under that
/// same cover lives on (no life ends while covered), and shows a whole
/// life after the show at least.
#[test]
fn a_call_under_the_cover_its_clock_started_in_ends_no_toast() {
    let mut w = Window::new();
    w.phases.set_occluded(true);
    w.covered = true;
    w.run(0);
    let st = w.st;
    let mut id = None;
    w.phases.lease().update(st, |page, marks| {
        id = Some(
            page.toasts
                .edit(marks, |toasts| toasts.push(Toast::new("a"))),
        );
    });
    let id = id.expect("pushed");
    w.phases.dispatch(&mut w.pending, w.now);
    w.phases.frame(false, &mut w.delta);
    w.delta.reset();
    assert_eq!(w.shown(), [(0, id)], "built under the cover");
    // Its Build asked for a call: it comes under the same cover, past
    // the toast's end.
    let call = ms(TOAST_LIFE) + 1_000;
    w.run(call);
    assert_eq!(w.shown(), [(0, id)], "no life ends while covered");
    w.phases.set_occluded(false);
    w.covered = false;
    let show = call + 1_000;
    w.run(show);
    w.idle(show + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, id)], "a whole life after the show");
    w.idle(show + 2 * ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "then it goes");
}

/// A toast pushed after the window was covered and shown again starts its
/// clock in the window's covers and shows as they stand at its frame: it
/// shows exactly one life, not a second one for a cover it never saw.
#[test]
fn a_toast_pushed_after_a_cover_and_a_show_lives_one_life() {
    let mut w = Window::new();
    w.phases.set_occluded(true);
    w.covered = true;
    w.run(1_000);
    w.phases.set_occluded(false);
    w.covered = false;
    w.run(2_000);
    let a = w.push(Toast::new("a"), 3_000);
    w.idle(3_000 + ms(TOAST_LIFE) - 1);
    assert_eq!(w.shown(), [(0, a)], "a whole life from its frame");
    w.idle(3_000 + ms(TOAST_LIFE));
    assert!(w.shown().is_empty(), "and no second one");
}

/// Past eight waiting, the oldest waiting toast without an action goes,
/// and is counted; with an action on every one, the oldest. A toast keyed
/// like a waiting one takes its place in the queue.
#[test]
fn past_eight_waiting_the_oldest_without_an_action_goes() {
    let mut toasts = Toasts::<Msg>::new();
    for _ in 0..TOAST_PLACES {
        toasts.push(Toast::new("shown").stay());
    }
    let waiting: Vec<ToastId> = (0..TOAST_WAITING as u32)
        .map(|n| {
            let toast = Toast::new("waits");
            let toast = if n == 1 || n == 4 {
                toast
            } else {
                toast.action("Undo", Msg(n))
            };
            toasts.push(toast)
        })
        .collect();
    assert_eq!((toasts.waiting(), toasts.dropped()), (TOAST_WAITING, 0));
    let late = toasts.push(Toast::new("late").action("Undo", Msg(99)));
    assert_eq!((toasts.waiting(), toasts.dropped()), (TOAST_WAITING, 1));
    assert!(
        toasts.get(waiting[1]).is_none(),
        "the oldest plain one goes"
    );
    assert!(toasts.get(waiting[0]).is_some() && toasts.get(waiting[4]).is_some());
    assert!(toasts.get(late).is_some());
    let keyed = toasts.push(Toast::new("keyed").key(3).action("Undo", Msg(100)));
    assert_eq!(toasts.dropped(), 2, "the next plain one");
    assert!(toasts.get(waiting[4]).is_none());
    let again = toasts.push(Toast::new("keyed again").key(3).action("Undo", Msg(101)));
    assert_eq!(
        (toasts.waiting(), toasts.dropped()),
        (TOAST_WAITING, 2),
        "in its place"
    );
    assert!(toasts.get(keyed).is_none() && toasts.get(again).is_some());
    let last = toasts.push(Toast::new("last").action("Undo", Msg(102)));
    assert_eq!(toasts.dropped(), 3, "all with an action: the oldest");
    assert!(toasts.get(waiting[0]).is_none() && toasts.get(last).is_some());
}
