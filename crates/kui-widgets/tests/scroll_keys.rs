//! The keys that scroll, and a press on the scrollbar's track: which way and
//! how far each moves, who hears a key a scroll leaves, and when a held press
//! stops.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{Axis, Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{
    Body, Config, EventCx, Marks, MeasureCx, Phases, PlaceCx, Rd, StateId, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::list::{List, ListPos, ListState};
use kui_widgets::{
    Component, Container, Scroll, ScrollAt, ScrollAxes, ScrollBarBody, ScrollExtent, ScrollKey,
    ScrollModel, ScrollState, ScrollStep, ScrollSteps, Spacer, Ui, Widget, WidgetInput, scroll_key,
    scroll_step,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 1_024,
    edits: 512,
    ids: 1_024,
};
const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;
const ALT: Modifiers = Modifiers::ALT;
const CMD: Modifiers = Modifiers::SUPER;
const PAGE_DOWN: Key = Key::Named(NamedKey::PageDown);
const DOWN: Key = Key::Named(NamedKey::ArrowDown);
const SPACE: Key = Key::Named(NamedKey::Space);

thread_local! {
    /// The nodes a view named, by name, the last naming last.
    static NODES: RefCell<Vec<(&'static str, NodeId)>> = const { RefCell::new(Vec::new()) };
    /// The fresh keys the leaves heard, and which leaf.
    static HEARD: RefCell<Vec<(&'static str, Key)>> = const { RefCell::new(Vec::new()) };
    /// How many times a leaf's deadline fired.
    static FIRED: Cell<u32> = const { Cell::new(0) };
}

fn note(name: &'static str, node: Option<NodeId>) {
    NODES.with_borrow_mut(|nodes| nodes.push((name, node.expect("mounted"))));
}

fn node(name: &str) -> NodeId {
    NODES.with_borrow(|nodes| {
        let named = nodes.iter().rev().find(|node| node.0 == name);
        named.expect("named").1
    })
}

fn heard() -> Vec<(&'static str, Key)> {
    HEARD.with_borrow_mut(std::mem::take)
}

/// A 60 x 30 leaf that records the keys it hears and handles none.
#[derive(PartialEq)]
struct Leaf(&'static str, NodeFlags);

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(60.0, 30.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let name = cx.widget::<Leaf>().expect("a leaf").0;
        match *event {
            Event::Key {
                key,
                pressed: true,
                repeat: false,
                ..
            } => HEARD.with_borrow_mut(|heard| heard.push((name, key))),
            Event::Deadline { .. } => FIRED.set(FIRED.get() + 1),
            Event::Down { .. } => return Handled::Yes,
            _ => {}
        }
        Handled::No
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: self.1,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> LeafBody {
        LeafBody
    }
}

/// A control: it takes presses and the focus, not the focus by a click.
fn control() -> NodeFlags {
    NodeFlags::POINTER | NodeFlags::FOCUSABLE
}

/// A field: a click focuses it, and it types plain keys.
fn field() -> NodeFlags {
    control() | NodeFlags::CLICK_FOCUS | NodeFlags::TEXT_ENTRY
}

/// Lays its child out, or hides it: keeps it mounted, not measured.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hide(bool);

impl Body for Hide {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let limits = cx.constraints();
        match cx.first_child() {
            Some(child) if !self.0 => cx.measure(child, limits),
            _ => limits.constrain(Size::ZERO),
        }
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child()
            && !self.0
        {
            cx.place(child, 0.0, 0.0);
        }
    }
}

impl Container for Hide {}

kui_core::state! {
    struct Model {
        /// The inner content's height.
        height: Local<f32>,
        /// Whether the inner scroll is laid out.
        shown: Local<bool>,
    }
}

/// What a view shows: two scrolls, a list and the sizes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ids {
    outer: StateId<ScrollState>,
    inner: StateId<ScrollState>,
    list: StateId<ListState>,
    model: StateId<Model>,
}

struct Screen {
    ids: Ids,
    view: fn(&mut Ui<'_>, Ids),
}

impl PartialEq for Screen {
    fn eq(&self, other: &Self) -> bool {
        self.ids == other.ids && std::ptr::fn_addr_eq(self.view, other.view)
    }
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        (self.view)(ui, self.ids);
    }
}

struct Window {
    phases: Phases,
    ids: Ids,
    delta: FrameDelta,
    pending: Pending,
    now: Instant,
}

const LIST_ROWS: u32 = 10_000_000;
const PITCH: f32 = 20.0;

impl Window {
    fn new(view: fn(&mut Ui<'_>, Ids)) -> Self {
        Self::with_list(view, LIST_ROWS, PITCH)
    }

    fn with_list(view: fn(&mut Ui<'_>, Ids), rows: u32, pitch: f32) -> Self {
        NODES.with_borrow_mut(Vec::clear);
        let _ = heard();
        let config = Config {
            nodes: 1_024,
            rows: 256,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let ids = Ids {
            outer: lease.insert_state(ScrollState::new),
            inner: lease.insert_state(ScrollState::new),
            list: lease.insert_state(|cx| ListState::at(cx, rows, pitch, 2.0, ListPos::default())),
            model: lease.insert_state(|cx| Model {
                height: cx.local(1_000.0),
                shown: cx.local(true),
            }),
        };
        let phases = unrooted.root(themes.root(Screen { ids, view }));
        let mut window = Self {
            phases,
            ids,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            now: Instant::now(),
        };
        window.send(&[]);
        window
    }

    /// Dispatch `inputs` at the window's time, then a frame.
    fn send(&mut self, inputs: &[Input]) {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, self.now);
        self.delta.reset();
        let frame = self.phases.frame(false, &mut self.delta);
        assert_eq!(frame.deferred, 0, "no phase write is deferred");
        self.phases.rehover(self.now);
    }

    /// Let `ms` pass, then dispatch what came due.
    fn wait(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        self.send(&[]);
    }

    /// Milliseconds until the armed deadline, if one is.
    fn armed(&self) -> Option<u128> {
        let at = self.phases.next_deadline()?;
        Some(at.saturating_duration_since(self.now).as_millis())
    }

    fn key(&self, key: Key, modifiers: Modifiers, pressed: bool, repeat: bool) -> Input {
        Input::Key {
            key,
            code: None,
            pressed,
            repeat,
            modifiers,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(self.now),
        }
    }

    /// A fresh press of `key`, held.
    fn press(&mut self, key: Key, modifiers: Modifiers) {
        let input = self.key(key, modifiers, true, false);
        self.send(&[input]);
    }

    fn repeat(&mut self, key: Key) {
        let input = self.key(key, NONE, true, true);
        self.send(&[input]);
    }

    fn release(&mut self, key: Key) {
        let input = self.key(key, NONE, false, false);
        self.send(&[input]);
    }

    fn tap(&mut self, key: Key, modifiers: Modifiers) {
        self.press(key, modifiers);
        self.release(key);
    }

    fn focus(&mut self, name: &str) {
        self.phases.lease().focus(Some(node(name)));
        self.send(&[]);
        assert_eq!(self.phases.focused(), Some(node(name)), "{name}");
    }

    /// The drawn offset of a scroll.
    fn at(&mut self, scroll: StateId<ScrollState>) -> [f32; 2] {
        ScrollState::shown_offset(&self.phases.lease(), scroll, ScrollAxes::Both)
    }

    fn put(&mut self, scroll: StateId<ScrollState>, x: f32, y: f32) {
        ScrollState::set_offset(&mut self.phases.lease(), scroll, x, y);
        self.send(&[]);
    }

    /// How far down its range the list is, and the last row it realizes.
    fn list(&mut self) -> (f64, u32) {
        let lease = self.phases.lease();
        let list = lease.state(self.ids.list).expect("the list");
        let fraction = list.shown(&lease, ScrollAxes::Vertical).fraction[1];
        (f64::from(fraction), list.window(&lease).end)
    }

    /// The list's drawn offset in points, near its top.
    fn list_y(&mut self) -> f32 {
        let lease = self.phases.lease();
        let list = lease.state(self.ids.list).expect("the list");
        list.shown(&lease, ScrollAxes::Vertical).offset[1]
    }

    fn model(&mut self, f: impl FnOnce(&mut Model, &mut kui_core::phase::Marks) + 'static) {
        let model = self.ids.model;
        self.phases.lease().update(model, f);
        self.send(&[]);
    }

    /// Where `point` of the inner scroll's bar is in the window.
    fn bar(&self, x: f32, y: f32) -> Point {
        self.bar_of::<ScrollBarBody>(x, y)
    }

    /// Where `point` of the first bar of body `B` is in the window.
    fn bar_of<B: Body>(&self, x: f32, y: f32) -> Point {
        let nodes = self.phases.nodes();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if self.phases.body::<B>(node).is_some() {
                let [x0, y0] = self.origin(node);
                return Point::new(x0 + x, y0 + y);
            }
            stack.extend(nodes.children(node).expect("mounted").iter());
        }
        panic!("no bar");
    }

    fn origin(&self, node: NodeId) -> [f32; 2] {
        let mut at = [0.0, 0.0];
        for up in self.phases.nodes().ancestors(node) {
            let rect = self.phases.rect(up).expect("laid out");
            at = [at[0] + rect[0], at[1] + rect[1]];
        }
        at
    }

    fn move_to(&self, at: Point) -> Input {
        let stamp = Stamp::at(self.now);
        Input::Move { at, stamp }
    }

    fn down(&mut self, at: Point, modifiers: Modifiers) {
        let down = Input::Down {
            button: Pointer::Primary,
            at,
            modifiers,
            stamp: Stamp::at(self.now),
        };
        let over = self.move_to(at);
        self.send(&[over, down]);
    }

    fn up(&mut self, at: Point) {
        let up = Input::Up {
            button: Pointer::Primary,
            at,
            modifiers: NONE,
            stamp: Stamp::at(self.now),
        };
        self.send(&[up]);
    }
}

/// A scroll of both axes, 200 x 200 over 1,000 x 1,000, that takes the focus.
fn both(ui: &mut Ui<'_>, ids: Ids) {
    let size = SizedBox::fixed(Size::new(200.0, 200.0));
    ui.sized(size).show(|ui| {
        let scroll = ui.scroll(ids.inner).both().focusable(true);
        note(
            "scroll",
            scroll.show(|ui| {
                ui.add(Spacer::fixed(Size::new(1_000.0, 1_000.0)));
            }),
        );
    });
}

#[test]
fn each_key_moves_its_axis_by_its_step() {
    use NamedKey::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, Home, PageDown, PageUp, Space};
    let mut win = Window::new(both);
    win.focus("scroll");
    let scroll = win.ids.inner;
    // A page of 200 points keeps an eighth, 25, in view.
    let moves = [
        (ArrowUp, NONE, [400.0, 360.0]),
        (ArrowDown, NONE, [400.0, 440.0]),
        (ArrowLeft, NONE, [360.0, 400.0]),
        (ArrowRight, NONE, [440.0, 400.0]),
        (ArrowUp, ALT, [400.0, 225.0]),
        (ArrowDown, ALT, [400.0, 575.0]),
        (ArrowLeft, ALT, [225.0, 400.0]),
        (ArrowRight, ALT, [575.0, 400.0]),
        (ArrowUp, CMD, [400.0, 0.0]),
        (ArrowDown, CMD, [400.0, 800.0]),
        (ArrowLeft, CMD, [0.0, 400.0]),
        (ArrowRight, CMD, [800.0, 400.0]),
        (PageUp, NONE, [400.0, 225.0]),
        (PageDown, NONE, [400.0, 575.0]),
        (Space, NONE, [400.0, 575.0]),
        (Space, SHIFT, [400.0, 225.0]),
        (Home, NONE, [400.0, 0.0]),
        (End, NONE, [400.0, 800.0]),
    ];
    for (key, modifiers, to) in moves {
        win.put(scroll, 400.0, 400.0);
        win.tap(Key::Named(key), modifiers);
        assert_eq!(win.at(scroll), to, "{key:?} {modifiers:?}");
    }
    // An end is the whole range away from the other end.
    win.put(scroll, 0.0, 0.0);
    win.tap(Key::Named(End), NONE);
    assert_eq!(win.at(scroll), [0.0, 800.0], "End from the top");
    win.tap(Key::Named(ArrowLeft), CMD);
    win.tap(Key::Named(ArrowRight), CMD);
    assert_eq!(
        win.at(scroll),
        [800.0, 800.0],
        "Command-Right from the left"
    );
    win.tap(Key::Named(Home), NONE);
    assert_eq!(win.at(scroll), [800.0, 0.0], "Home from the bottom");
    let passes = [
        (ArrowDown, SHIFT),
        (ArrowDown, Modifiers::CONTROL),
        (ArrowDown, ALT | CMD),
        (ArrowDown, ALT | SHIFT),
        (PageDown, ALT),
        (PageDown, SHIFT),
        (Space, ALT),
        (Space, SHIFT | ALT),
        (Space, Modifiers::CONTROL),
        (Home, SHIFT),
        (End, CMD),
        (NamedKey::Enter, NONE),
        (NamedKey::Escape, NONE),
    ];
    win.put(scroll, 400.0, 400.0);
    for (key, modifiers) in passes {
        assert_eq!(scroll_key(Key::Named(key), modifiers), None);
        win.tap(Key::Named(key), modifiers);
        assert_eq!(win.at(scroll), [400.0, 400.0], "{key:?} {modifiers:?}");
    }
    win.tap(Key::Character('j'), NONE);
    assert_eq!(win.at(scroll), [400.0, 400.0]);
}

/// A step never passes content by, in a viewport of any length.
#[test]
fn steps_fit_the_viewport() {
    assert_eq!(
        ScrollSteps::of(800.0),
        ScrollSteps {
            line: 40.0,
            page: 760.0
        }
    );
    assert_eq!(
        ScrollSteps::of(32.0),
        ScrollSteps {
            line: 28.0,
            page: 28.0
        }
    );
    for length in [0.0, -5.0, f32::NAN, f32::INFINITY] {
        assert_eq!(ScrollSteps::of(length), ScrollSteps::default(), "{length}");
    }
}

/// A strip that scrolls only across, in a page that scrolls down, with a
/// control in the strip.
fn strip(ui: &mut Ui<'_>, ids: Ids) {
    let page = SizedBox::fixed(Size::new(200.0, 200.0));
    ui.sized(page).show(|ui| {
        ui.scroll(ids.outer).show(|ui| {
            ui.column().show(|ui| {
                let strip = SizedBox::fixed(Size::new(200.0, 50.0));
                ui.sized(strip).show(|ui| {
                    ui.scroll(ids.inner).horizontal().show(|ui| {
                        ui.row().show(|ui| {
                            note("control", ui.add(Leaf("control", control())));
                            ui.add(Spacer::fixed(Size::new(1_000.0, 50.0)));
                        });
                    });
                });
                ui.add(Spacer::fixed(Size::new(200.0, 1_000.0)));
            });
        });
    });
}

#[test]
fn a_strip_that_scrolls_across_passes_the_keys_that_go_down() {
    use NamedKey::{ArrowDown, ArrowLeft, ArrowRight, End, Home, PageDown, Space};
    let mut win = Window::new(strip);
    win.focus("control");
    let (page, strip) = (win.ids.outer, win.ids.inner);
    let mut y = 0.0;
    for (key, by) in [(PageDown, 175.0), (Space, 175.0), (ArrowDown, 40.0)] {
        win.tap(Key::Named(key), NONE);
        y += by;
        assert_eq!(win.at(page), [0.0, y], "{key:?}");
        assert_eq!(win.at(strip), [0.0, 0.0], "{key:?}");
    }
    win.tap(Key::Named(End), NONE);
    assert_eq!(win.at(page), [0.0, 850.0]);
    win.tap(Key::Named(Home), NONE);
    assert_eq!(win.at(page), [0.0, 0.0]);
    win.tap(Key::Named(ArrowRight), NONE);
    assert_eq!(win.at(strip), [40.0, 0.0]);
    win.tap(Key::Named(ArrowLeft), CMD);
    assert_eq!(win.at(strip), [0.0, 0.0]);
    assert_eq!(win.at(page), [0.0, 0.0]);
}

/// A scroll of 1,000 points shown 200 high, with a control, in a page of
/// its own, with another control above it.
fn nested(ui: &mut Ui<'_>, ids: Ids) {
    let (height, shown) = {
        let model = ui.state(ids.model);
        (*ui.read(&model.height), *ui.read(&model.shown))
    };
    let page = SizedBox::fixed(Size::new(220.0, 300.0));
    ui.sized(page).show(|ui| {
        ui.scroll(ids.outer).show(|ui| {
            ui.column().show(|ui| {
                let inner = SizedBox::fixed(Size::new(220.0, 200.0));
                ui.sized(inner).show(|ui| {
                    ui.container(Hide(!shown)).show(|ui| {
                        let scroll = ui.scroll(ids.inner).scrollbar(true);
                        scroll.show(|ui| {
                            ui.column().show(|ui| {
                                note("control", ui.add(Leaf("control", control())));
                                ui.add(Spacer::fixed(Size::new(200.0, height - 30.0)));
                            });
                        });
                    });
                });
                note("field", ui.add(Leaf("field", field())));
                ui.add(Spacer::fixed(Size::new(200.0, 1_000.0)));
            });
        });
    });
}

#[test]
fn a_key_at_the_end_goes_on_to_the_page_when_it_is_pressed_afresh() {
    let mut win = Window::new(nested);
    win.focus("control");
    let (page, inner) = (win.ids.outer, win.ids.inner);
    win.put(inner, 0.0, 780.0);
    // Held through the end: the press is the inner scroll's.
    win.press(DOWN, NONE);
    for _ in 0..5 {
        win.repeat(DOWN);
    }
    win.release(DOWN);
    assert_eq!(win.at(inner), [0.0, 800.0]);
    assert_eq!(win.at(page), [0.0, 0.0], "a held key does not go on");
    win.tap(DOWN, NONE);
    assert_eq!(win.at(page), [0.0, 40.0], "a fresh one does");
    // A key held while there is room goes on moving.
    win.put(inner, 0.0, 0.0);
    win.press(PAGE_DOWN, NONE);
    win.repeat(PAGE_DOWN);
    win.repeat(PAGE_DOWN);
    assert_eq!(win.at(inner), [0.0, 525.0]);
}

/// A focused field inside keeps every key but Page Up and Page Down, whether
/// or not it uses them.
#[test]
fn a_focused_field_keeps_the_keys_it_edits_with() {
    use NamedKey::{ArrowDown, ArrowRight, End, Home, PageUp, Space};
    let mut win = Window::new(nested);
    win.focus("field");
    let page = win.ids.outer;
    win.put(page, 0.0, 400.0);
    let _ = heard();
    let keys = [
        (ArrowDown, NONE),
        (ArrowDown, ALT),
        (ArrowDown, CMD),
        (ArrowRight, NONE),
        (Space, NONE),
        (Space, SHIFT),
        (Home, NONE),
        (End, NONE),
    ];
    for (key, modifiers) in keys {
        win.tap(Key::Named(key), modifiers);
        assert_eq!(win.at(page), [0.0, 400.0], "{key:?} {modifiers:?}");
        assert_eq!(heard(), [("field", Key::Named(key))]);
    }
    win.tap(PAGE_DOWN, NONE);
    assert_eq!(win.at(page), [0.0, 662.5], "a page of 300 less 37.5");
    win.tap(Key::Named(PageUp), NONE);
    assert_eq!(win.at(page), [0.0, 400.0]);
}

/// Content with keys of its own: `scroll_keys(false)`, over a hotkey node.
fn own_keys(ui: &mut Ui<'_>, ids: Ids) {
    ui.column().show(|ui| {
        ui.add(Leaf("hotkeys", NodeFlags::HOTKEYS));
        for (name, scroll, on) in [("off", ids.inner, false), ("on", ids.outer, true)] {
            ui.sized(SizedBox::fixed(Size::new(200.0, 150.0)))
                .key(u64::from(on))
                .show(|ui| {
                    let node = ui.scroll(scroll).focusable(true).scroll_keys(on);
                    note(
                        name,
                        node.show(|ui| {
                            ui.add(Spacer::fixed(Size::new(200.0, 1_000.0)));
                        }),
                    );
                });
        }
    });
}

#[test]
fn a_scroll_with_its_keys_off_passes_them_to_the_apps_last_stop() {
    let mut win = Window::new(own_keys);
    win.focus("off");
    let _ = heard();
    for key in [SPACE, PAGE_DOWN, DOWN] {
        win.tap(key, NONE);
        assert_eq!(heard(), [("hotkeys", key)]);
    }
    let (off, on) = (win.ids.inner, win.ids.outer);
    assert_eq!(win.at(off), [0.0, 0.0]);
    win.focus("on");
    win.tap(SPACE, NONE);
    assert_eq!(heard(), [], "the scroll took it first");
    assert!(win.at(on)[1] > 0.0);
}

/// A focusable page with a control, a field and plain content.
fn page(ui: &mut Ui<'_>, ids: Ids) {
    ui.column().show(|ui| {
        note("first", ui.add(Leaf("first", control())));
        let size = SizedBox::fixed(Size::new(220.0, 200.0));
        ui.sized(size).show(|ui| {
            let scroll = ui.scroll(ids.inner).focusable(true).scrollbar(true);
            note(
                "scroll",
                scroll.show(|ui| {
                    ui.column().show(|ui| {
                        note("control", ui.add(Leaf("control", control())));
                        note("field", ui.add(Leaf("field", field())));
                        note("content", ui.add(Spacer::fixed(Size::new(200.0, 1_000.0))));
                    });
                }),
            );
        });
    });
}

#[test]
fn a_focusable_scroll_takes_the_focus_from_a_press_on_its_content_only() {
    let mut win = Window::new(page);
    let middle = |win: &Window, name: &str| {
        let [x, y] = win.origin(node(name));
        Point::new(x + 20.0, y + 10.0)
    };
    let focused = |win: &Window| win.phases.focused();

    let field = middle(&win, "field");
    win.down(field, NONE);
    win.up(field);
    assert_eq!(focused(&win), Some(node("field")));
    // A press on a control, the thumb or the track leaves it there.
    for at in [
        middle(&win, "control"),
        win.bar(215.0, 10.0),
        win.bar(215.0, 190.0),
    ] {
        win.down(at, NONE);
        win.up(at);
        assert_eq!(focused(&win), Some(node("field")), "{at:?}");
    }
    win.put(win.ids.inner, 0.0, 0.0);
    let content = middle(&win, "content");
    win.down(content, NONE);
    win.up(content);
    assert_eq!(focused(&win), Some(node("scroll")));
    win.tap(SPACE, NONE);
    let inner = win.ids.inner;
    assert_eq!(win.at(inner), [0.0, 175.0]);
    // Tab stops on it.
    win.focus("first");
    win.tap(Key::Named(NamedKey::Tab), NONE);
    assert_eq!(focused(&win), Some(node("scroll")));
}

/// A list 200 points high, whose rows take the focus.
fn list(ui: &mut Ui<'_>, ids: Ids) {
    let size = SizedBox::fixed(Size::new(200.0, 200.0));
    ui.sized(size).show(|ui| {
        let list = List::of(ids.list).focusable(true);
        let rows = ui.list(list).row(
            |ui, position, ()| {
                let row = ui.add(Leaf("row", control()));
                if position == 2 {
                    note("row 2", row);
                }
            },
            (),
        );
        note("list", rows.show());
    });
}

#[test]
fn a_list_steps_by_whole_rows() {
    let mut win = Window::new(list);
    win.focus("list");
    win.tap(DOWN, NONE);
    assert_eq!(win.list_y(), PITCH);
    // Ten rows of 20 fit (the last one's gap need not): a page is nine.
    win.tap(PAGE_DOWN, NONE);
    assert_eq!(win.list_y(), 10.0 * PITCH);
    win.tap(Key::Named(NamedKey::PageUp), NONE);
    assert_eq!(win.list_y(), PITCH);
    win.tap(Key::Named(NamedKey::End), NONE);
    assert_eq!(win.list(), (1.0, LIST_ROWS));
    win.tap(Key::Named(NamedKey::Home), NONE);
    assert_eq!(win.list_y(), 0.0);

    // Rows taller than the viewport: a page still shows every part.
    let mut win = Window::with_list(list, 100, 300.0);
    win.focus("list");
    win.tap(PAGE_DOWN, NONE);
    assert_eq!(win.list_y(), 175.0);
    // A row that fits only with its gap left out (a pitch of 201 in 200):
    // a step of a pitch would pass over a point of the next row.
    let mut win = Window::with_list(list, 100, 201.0);
    win.focus("list");
    win.tap(PAGE_DOWN, NONE);
    assert_eq!(win.list_y(), 175.0);
}

/// A list 200 points high that is the window's main scroll, over rows
/// that take no focus (F-991).
fn main_list(ui: &mut Ui<'_>, ids: Ids) {
    let size = SizedBox::fixed(Size::new(200.0, 200.0));
    ui.sized(size).show(|ui| {
        let rows = ui.list(List::of(ids.list).main()).row(
            |ui, _, ()| {
                let _ = ui.add(Leaf("row", NodeFlags::NONE));
            },
            (),
        );
        note("list", rows.show());
    });
}

/// A main list takes the keys with nothing focused and moves by whole
/// rows, as a focused one does; a list that is not main hears none.
#[test]
fn a_main_list_takes_the_keys_with_nothing_focused() {
    let mut win = Window::new(main_list);
    assert_eq!(win.phases.focused(), None);
    assert_eq!(win.phases.lease().key_home(), Some(node("list")));
    win.tap(DOWN, NONE);
    assert_eq!(win.list_y(), PITCH);
    win.tap(PAGE_DOWN, NONE);
    assert_eq!(win.list_y(), 10.0 * PITCH);
    win.tap(Key::Named(NamedKey::End), NONE);
    assert_eq!(win.list(), (1.0, LIST_ROWS));
    win.tap(Key::Named(NamedKey::Home), NONE);
    assert_eq!(win.list_y(), 0.0);

    let mut win = Window::new(list);
    assert_eq!(win.phases.lease().key_home(), None, "not main");
    win.tap(DOWN, NONE);
    assert_eq!(win.list_y(), 0.0, "no focus, not main: nothing hears it");
}

/// A key held in a focused row goes on after the row left the window: its
/// row stays mounted, so the press keeps its holder.
#[test]
fn a_held_key_outlives_its_focused_rows_place_in_the_window() {
    let mut win = Window::new(list);
    win.focus("row 2");
    win.press(PAGE_DOWN, NONE);
    for pages in 2..=40_u16 {
        win.repeat(PAGE_DOWN);
        let (_, end) = win.list();
        assert!(end >= 9 * u32::from(pages), "page {pages}: {end}");
    }
    assert_eq!(win.phases.focused(), Some(node("row 2")));
}

/// Nothing scrolls: no scroll holds the focus, and the app makes the move.
#[test]
fn an_app_makes_a_keys_move_itself() {
    let mut win = Window::new(both);
    let scroll = win.ids.inner;
    win.tap(SPACE, NONE);
    assert_eq!(win.at(scroll), [0.0, 0.0], "no focus: no scroll hears it");
    let to = scroll_key(SPACE, NONE).expect("a page down");
    let want = ScrollKey {
        axis: Axis::Column,
        forward: true,
        step: ScrollStep::Page,
    };
    assert_eq!(to, want);
    let axes = ScrollAxes::Both;
    assert!(scroll_step(&mut win.phases.lease(), scroll, axes, to));
    win.send(&[]);
    assert_eq!(win.at(scroll), [0.0, 175.0]);
    // On an axis the caller does not scroll, and at an end: no move.
    let across = ScrollAxes::Horizontal;
    assert!(!scroll_step(&mut win.phases.lease(), scroll, across, to));
    win.put(scroll, 0.0, 800.0);
    assert!(!scroll_step(&mut win.phases.lease(), scroll, axes, to));
}

// The inner scroll of `nested` is 220 x 200 over 1,000: its track runs from 2
// to 198, its thumb is 196 / 5 = 39.2 long and travels 156.8 over a range of
// 800 points. A page is 175.

#[test]
fn a_press_on_the_track_pages_until_the_thumb_is_there() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    // Offset 525 puts the thumb at 104.9..144.1: it covers 120.
    let press = win.bar(215.0, 120.0);
    win.down(press, NONE);
    assert_eq!(win.at(inner), [0.0, 175.0], "a page at once");
    assert_eq!(win.armed(), Some(500));
    win.wait(499);
    assert_eq!(win.at(inner), [0.0, 175.0]);
    win.wait(1);
    assert_eq!(win.at(inner), [0.0, 350.0]);
    assert_eq!(win.armed(), Some(50));
    // A late dispatch keeps the beat: 8 ms late, the next is 42 away.
    win.wait(58);
    assert_eq!(win.at(inner), [0.0, 525.0]);
    assert_eq!(win.armed(), Some(42));
    win.wait(42);
    assert_eq!(win.at(inner), [0.0, 525.0], "the thumb is there");
    assert_eq!(win.armed(), None, "and nothing is armed");
    // A move back over the thumb, or before it, starts nothing.
    for y in [130.0, 20.0] {
        let to = win.move_to(win.bar(215.0, y));
        win.send(&[to]);
        assert_eq!(win.armed(), None, "{y}");
    }
    // Past it, the way the press went, it pages again.
    let to = win.move_to(win.bar(215.0, 190.0));
    win.send(&[to]);
    assert_eq!(win.armed(), Some(50));
    win.wait(50);
    assert_eq!(win.at(inner), [0.0, 700.0]);
    win.up(press);
    assert_eq!(win.armed(), None);
    win.wait(1_000);
    assert_eq!(win.at(inner), [0.0, 700.0]);

    // Before the thumb, it pages back.
    let press = win.bar(215.0, 5.0);
    win.down(press, NONE);
    assert_eq!(win.at(inner), [0.0, 525.0]);
    win.up(press);
    assert_eq!(win.at(win.ids.outer), [0.0, 0.0], "the page never moved");
}

/// A press in the strip's margin past the track, where the thumb never
/// comes, moves nothing and arms nothing, as past a macOS scroller's slot.
#[test]
fn a_press_past_the_tracks_end_moves_nothing() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let before = win.at(inner);
    let press = win.bar(215.0, 199.5);
    win.down(press, NONE);
    assert_eq!(win.armed(), None);
    win.wait(600);
    assert_eq!(win.at(inner), before);
    win.up(press);
}

thread_local! {
    /// [`Stuck`]'s scroll refuses every move while this is set.
    static STUCK: Cell<bool> = const { Cell::new(false) };
}

/// A plain scroll whose moves the model can refuse ([`STUCK`]): a page
/// that moves nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stuck(StateId<ScrollState>);

impl ScrollAt for Stuck {
    type S = ScrollState;
    type Model = ScrollState;

    fn state(self) -> StateId<ScrollState> {
        self.0
    }

    fn get(self, state: &ScrollState) -> &ScrollState {
        state
    }

    fn get_mut(self, state: &mut ScrollState) -> &mut ScrollState {
        state
    }

    fn scroll_by(
        self,
        root: &mut ScrollState,
        marks: &mut Marks,
        axes: ScrollAxes,
        d: [f32; 2],
    ) -> [f32; 2] {
        if STUCK.get() {
            [0.0, 0.0]
        } else {
            root.scroll_by(marks, axes, d)
        }
    }
}

/// The inner scroll alone, through [`Stuck`].
fn stuck(ui: &mut Ui<'_>, ids: Ids) {
    ui.sized(SizedBox::fixed(Size::new(220.0, 200.0)))
        .show(|ui| {
            ui.scroll(Stuck(ids.inner)).scrollbar(true).show(|ui| {
                ui.add(Spacer::fixed(Size::new(200.0, 1_000.0)));
            });
        });
}

/// A page the model refuses ends a held press and arms nothing; a first
/// one captures and arms nothing.
#[test]
fn a_page_that_moves_nothing_ends_the_press() {
    STUCK.set(false);
    let mut win = Window::new(stuck);
    let inner = win.ids.inner;
    let press = win.bar_of::<ScrollBarBody<Stuck>>(215.0, 190.0);
    win.down(press, NONE);
    assert_eq!(win.armed(), Some(500));
    let paged = win.at(inner);
    assert!(paged[1] > 0.0, "the first page moved");
    STUCK.set(true);
    win.wait(500);
    assert_eq!(win.at(inner), paged, "refused");
    assert_eq!(win.armed(), None, "a page that moves nothing arms nothing");
    win.up(press);
    win.down(press, NONE);
    assert_eq!(win.armed(), None, "nor does a first one");
    win.up(press);
    STUCK.set(false);
}

#[test]
fn a_held_press_ends_with_the_up_a_cancel_the_bar_and_the_page() {
    let press_at = |win: &mut Window| {
        let press = win.bar(215.0, 190.0);
        win.down(press, NONE);
        assert_eq!(win.armed(), Some(500));
        press
    };
    let cancel = |win: &mut Window| {
        let stamp = Stamp::at(win.now);
        win.send(&[Input::Cancel { stamp }]);
    };
    // The OS takes the pointer.
    let mut win = Window::new(nested);
    let _ = press_at(&mut win);
    cancel(&mut win);
    assert_eq!(win.armed(), None);

    // The content shrinks until it needs no bar, and grows again.
    let mut win = Window::new(nested);
    let _ = press_at(&mut win);
    win.model(|model, marks| {
        model.height.set(marks, 100.0);
    });
    win.wait(500);
    assert_eq!(win.armed(), None, "no bar: no page");
    win.model(|model, marks| {
        model.height.set(marks, 1_000.0);
    });
    let inner = win.ids.inner;
    let before = win.at(inner);
    win.wait(1_000);
    assert_eq!(win.at(inner), before, "the press does not come back");

    // The scroll is hidden after a move: it places a zero extent, so its
    // bar is gone. Hiding sends no cancel; the press ends by itself.
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = press_at(&mut win);
    let to = win.move_to(win.bar(215.0, 180.0));
    win.send(&[to]);
    let before = win.at(inner);
    win.model(|model, marks| {
        model.shown.set(marks, false);
    });
    assert_eq!(
        ScrollState::extent(&win.phases.lease(), inner),
        ScrollExtent::default(),
        "hidden, it places nothing: no bar"
    );
    win.wait(500);
    win.wait(500);
    assert_eq!(win.armed(), None, "hidden: no page");
    win.model(|model, marks| {
        model.shown.set(marks, true);
    });
    assert_eq!(win.at(inner), before, "shown again, at its place");
    let past = win.move_to(win.bar(215.0, 195.0));
    win.send(&[past]);
    win.wait(600);
    assert_eq!(win.at(inner), before, "the press is over");
    win.up(press);
}

/// A press waiting at the thumb ends when the bar goes (the content
/// shrinks until it needs none) and a move comes: once the bar is back, a
/// move past the thumb pages nothing.
#[test]
fn a_waiting_press_ends_when_the_bar_goes() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 60.0);
    win.down(press, NONE);
    for _ in 0..30 {
        win.wait(50);
    }
    assert_eq!(win.armed(), None, "it waits at the thumb");
    let at = win.at(inner);
    win.model(|model, marks| {
        model.height.set(marks, 100.0);
    });
    let away = win.move_to(win.bar(215.0, 62.0));
    win.send(&[away]);
    win.model(|model, marks| {
        model.height.set(marks, 1_000.0);
    });
    let past = win.move_to(win.bar(215.0, 190.0));
    win.send(&[past]);
    assert_eq!(win.armed(), None);
    win.wait(600);
    assert_eq!(win.at(inner), at, "the press is over");
    win.up(press);
}

/// A step of a hidden scroll (no extent, so zero steps) moves nothing and
/// keeps its place for when it shows again.
#[test]
fn a_hidden_scrolls_step_keeps_its_place() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    win.put(inner, 0.0, 300.0);
    win.model(|model, marks| {
        model.shown.set(marks, false);
    });
    for step in [ScrollStep::Line, ScrollStep::Page, ScrollStep::End] {
        let back = ScrollKey {
            axis: Axis::Column,
            forward: false,
            step,
        };
        let mut lease = win.phases.lease();
        assert!(
            !scroll_step(&mut lease, inner, ScrollAxes::Vertical, back),
            "{step:?}"
        );
    }
    win.model(|model, marks| {
        model.shown.set(marks, true);
    });
    assert_eq!(win.at(inner), [0.0, 300.0], "its place, kept");
}

/// A beat that fires a whole beat late pages once, and arms a whole beat
/// on: the missed page is skipped.
#[test]
fn a_late_beat_pages_once() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 190.0);
    win.down(press, NONE);
    win.wait(500);
    assert_eq!(win.at(inner), [0.0, 350.0]);
    win.wait(120);
    assert_eq!(win.at(inner), [0.0, 525.0], "one page, not two");
    assert_eq!(win.armed(), Some(50));
    win.up(press);
}

/// The content shrinks under a held press until its end is nearer: the press
/// stops there and does not run on.
#[test]
fn a_held_press_stops_at_an_end_that_came_nearer() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, NONE);
    win.model(|model, marks| {
        model.height.set(marks, 300.0);
    });
    for _ in 0..20 {
        win.wait(500);
    }
    assert_eq!(win.at(inner), [0.0, 100.0]);
    assert_eq!(win.armed(), None);
}

/// With Option the thumb's middle goes to the press, which drags on.
#[test]
fn a_press_with_option_jumps_and_drags() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, ALT);
    // The thumb's start at 120 - 19.6 = 100.4, 98.4 of its 156.8 travel.
    let y = win.at(inner)[1];
    assert!((y - 98.4 / 156.8 * 800.0).abs() < 0.01, "{y}");
    assert_eq!(win.armed(), None);
    let to = win.move_to(win.bar(215.0, 130.0));
    win.send(&[to]);
    let y = win.at(inner)[1];
    assert!((y - 108.4 / 156.8 * 800.0).abs() < 0.01, "{y}");
    win.up(press);
}

/// With the system set to jump to the spot that's clicked, a plain press
/// jumps there and drags on, as an Option press does by default.
#[test]
fn a_press_jumps_when_the_setting_says_to() {
    let mut win = Window::new(nested);
    win.phases.set_scroll_track_jumps(true);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, NONE);
    // The thumb's start at 120 - 19.6 = 100.4, 98.4 of its 156.8 travel.
    let y = win.at(inner)[1];
    assert!((y - 98.4 / 156.8 * 800.0).abs() < 0.01, "{y}");
    assert_eq!(win.armed(), None);
    // Turned off while the press is held, the press goes on as a drag.
    win.phases.set_scroll_track_jumps(false);
    let to = win.move_to(win.bar(215.0, 130.0));
    win.send(&[to]);
    let y = win.at(inner)[1];
    assert!((y - 108.4 / 156.8 * 800.0).abs() < 0.01, "{y}");
    win.up(press);
}

/// With the system set to jump, Option pages: once at the down, then again
/// after 500 ms, as a plain press does by default. A press reads the setting
/// at its down: turned off while it is held, the press goes on paging.
#[test]
fn an_option_press_pages_when_the_setting_jumps() {
    let mut win = Window::new(nested);
    win.phases.set_scroll_track_jumps(true);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, ALT);
    assert_eq!(win.at(inner), [0.0, 175.0], "a page at once");
    assert_eq!(win.armed(), Some(500));
    win.phases.set_scroll_track_jumps(false);
    win.wait(500);
    assert_eq!(win.at(inner), [0.0, 350.0], "and again");
    win.up(press);
    assert_eq!(win.armed(), None);
}

/// Shift alone changes nothing on the track (only Option swaps the two):
/// with the setting to jump, a Shift-press jumps; with the default, it
/// pages.
#[test]
fn a_shift_press_does_what_a_plain_press_does() {
    let mut win = Window::new(nested);
    win.phases.set_scroll_track_jumps(true);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, SHIFT);
    let y = win.at(inner)[1];
    assert!((y - 98.4 / 156.8 * 800.0).abs() < 0.01, "jumps: {y}");
    assert_eq!(win.armed(), None);
    win.up(press);

    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, SHIFT);
    assert_eq!(win.at(inner), [0.0, 175.0], "pages");
    assert_eq!(win.armed(), Some(500));
    win.up(press);
}

/// Option with Shift swaps the two as Option alone does: by default the
/// press jumps; with the setting to jump, it pages.
#[test]
fn option_with_shift_swaps_the_two() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, ALT | SHIFT);
    let y = win.at(inner)[1];
    assert!((y - 98.4 / 156.8 * 800.0).abs() < 0.01, "jumps: {y}");
    assert_eq!(win.armed(), None);
    win.up(press);

    let mut win = Window::new(nested);
    win.phases.set_scroll_track_jumps(true);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, ALT | SHIFT);
    assert_eq!(win.at(inner), [0.0, 175.0], "pages");
    assert_eq!(win.armed(), Some(500));
    win.up(press);
}

/// A scroll 200 points wide over 1,000, with its bar along the bottom: its
/// track runs from 2 to 198, its thumb is 39.2 long and travels 156.8 over a
/// range of 800 points. A page is 175.
fn across(ui: &mut Ui<'_>, ids: Ids) {
    let size = SizedBox::fixed(Size::new(200.0, 220.0));
    ui.sized(size).show(|ui| {
        let scroll = ui.scroll(ids.inner).horizontal().scrollbar(true);
        scroll.show(|ui| {
            ui.add(Spacer::fixed(Size::new(1_000.0, 200.0)));
        });
    });
}

/// The horizontal track under both settings: a plain press pages and an
/// Option press jumps by default, and the two swap when the setting jumps.
#[test]
fn a_press_on_a_horizontal_track_pages_or_jumps_as_set() {
    for jumps in [false, true] {
        for option in [false, true] {
            let mut win = Window::new(across);
            win.phases.set_scroll_track_jumps(jumps);
            let inner = win.ids.inner;
            let press = win.bar(120.0, 215.0);
            win.down(press, if option { ALT } else { NONE });
            let case = format!("setting jumps: {jumps}, Option: {option}");
            if jumps == option {
                assert_eq!(win.at(inner), [175.0, 0.0], "pages ({case})");
                assert_eq!(win.armed(), Some(500), "{case}");
            } else {
                // The thumb's start at 120 - 19.6 = 100.4, 98.4 of its
                // 156.8 travel.
                let [x, y] = win.at(inner);
                assert!(
                    (x - 98.4 / 156.8 * 800.0).abs() < 0.01,
                    "jumps ({case}): {x}"
                );
                assert_eq!(y, 0.0, "{case}");
                assert_eq!(win.armed(), None, "{case}");
            }
            win.up(press);
        }
    }
}

/// A plain press that pages goes on paging when the setting turns to jump
/// while it is held: a press reads the setting at its down.
#[test]
fn a_paging_press_keeps_paging_when_the_setting_turns_to_jump() {
    let mut win = Window::new(nested);
    let inner = win.ids.inner;
    let press = win.bar(215.0, 120.0);
    win.down(press, NONE);
    assert_eq!(win.at(inner), [0.0, 175.0], "a page at once");
    win.phases.set_scroll_track_jumps(true);
    win.wait(500);
    assert_eq!(win.at(inner), [0.0, 350.0], "and again");
    win.up(press);
    assert_eq!(win.armed(), None);
}

/// Eight controls that hold every deadline the window has, beside the bar.
fn crowded(ui: &mut Ui<'_>, ids: Ids) {
    ui.column().show(|ui| {
        ui.row().show(|ui| {
            for (key, name) in (0_u64..).zip(["a", "b", "c", "d", "e", "f", "g", "h"]) {
                ui.keyed(key, |ui| note(name, ui.add(Leaf(name, control()))));
            }
        });
        nested(ui, ids);
    });
}

/// The window's deadlines are all held: the press pages once and goes on
/// without a repeat.
#[test]
fn a_press_with_no_deadline_left_pages_once() {
    let mut win = Window::new(crowded);
    let far = win.now + Duration::from_hours(1);
    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let mut lease = win.phases.lease();
        assert!(lease.arm_deadline(node(name), Some(far)), "{name}");
    }
    let inner = win.ids.inner;
    let press = win.bar(215.0, 190.0);
    win.down(press, NONE);
    win.wait(2_000);
    assert_eq!(win.at(inner), [0.0, 175.0]);
    // A deadline comes free: a move past the thumb tries again.
    let _ = win.phases.lease().arm_deadline(node("a"), None);
    let past = win.move_to(win.bar(215.0, 192.0));
    win.send(&[past]);
    assert_eq!(win.armed(), Some(50));
    win.wait(50);
    assert_eq!(win.at(inner), [0.0, 350.0]);
    win.up(press);
    assert_eq!(FIRED.get(), 0, "no other node's deadline moved");
}

/// Seven deadlines held by others and the press's own: each beat frees the
/// press's slot as it fires, so its re-arm finds it and the beat goes on
/// (F-930: a re-arm refused would leave the press waiting, as at the thumb).
#[test]
fn a_press_in_a_crowded_window_keeps_its_beat() {
    let mut win = Window::new(crowded);
    let far = win.now + Duration::from_hours(1);
    for name in ["a", "b", "c", "d", "e", "f", "g"] {
        let mut lease = win.phases.lease();
        assert!(lease.arm_deadline(node(name), Some(far)), "{name}");
    }
    let inner = win.ids.inner;
    let press = win.bar(215.0, 190.0);
    win.down(press, NONE);
    assert_eq!(win.at(inner), [0.0, 175.0]);
    assert_eq!(win.armed(), Some(500));
    // The window is full: one more ask is refused.
    assert!(!win.phases.lease().arm_deadline(node("h"), Some(far)));
    win.wait(500);
    assert_eq!(win.at(inner), [0.0, 350.0]);
    assert_eq!(win.armed(), Some(50), "the beat re-armed in its own slot");
    win.wait(50);
    assert_eq!(win.at(inner), [0.0, 525.0]);
    win.up(press);
    assert_eq!(FIRED.get(), 0, "no other node's deadline moved");
}

/// The defaults: the keys on, no focus of its own.
#[test]
fn the_keys_are_on_and_the_focus_off_by_default() {
    let win = Window::new(both);
    let scroll = Scroll::new(win.ids.inner);
    assert!(scroll.scroll_keys && !scroll.focusable);
    let list = List::of(win.ids.list);
    assert!(list.scroll_keys && !list.focusable);
}
