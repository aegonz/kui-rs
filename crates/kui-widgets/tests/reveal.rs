//! A key's focus move shows the new focus in the scrolls around it
//! (F-925): Tab and Shift-Tab, a focus scope's arrows, a control taller
//! than the view, scrolls in scrolls, and a pointer's focus that moves
//! nothing. Once warm, a reveal allocates nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text,
};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{Action, ActionCx, Body, Config, MeasureCx, Phases, Rd, StateId, lane};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::list::{List, ListPos, ListState};
use kui_widgets::{
    AppRoot, Button, Component, Elevation, FocusScope, Lay, ScrollAxes, ScrollPortBody,
    ScrollState, Ui, Widget, WidgetProps,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

/// The view's height: four 20-point fields and half of a fifth.
const VIEW: f32 = 90.0;

kui_core::state! {
    struct Page {
        clicks: Local<u32>,
    }
}

/// A box Tab always stops at, `h` points tall, as a text field.
#[derive(PartialEq)]
struct Field(f32);

struct FieldBody;

impl Body for FieldBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let h = rd.widget::<Field>().0;
        cx.constraints().constrain(Size::new(40.0, h))
    }
}

impl Widget for Field {
    type Body = FieldBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::FOCUSABLE | NodeFlags::POINTER | NodeFlags::CLICK_FOCUS,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> FieldBody {
        FieldBody
    }
}

/// A key for the node named `name`.
fn id(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

type Names = Arc<Mutex<HashMap<&'static str, NodeId>>>;

const FIELDS: [&str; 8] = ["f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7"];
const INNER: [&str; 6] = ["i0", "i1", "i2", "i3", "i4", "i5"];

/// What the view scrolls.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Content {
    /// Eight 20-point fields in a column.
    Fields,
    /// Eight buttons in a column focus scope.
    Scope,
    /// A field, then one 150 points tall, then a field.
    Tall,
    /// A field, an inner scroll 60 tall of six fields, then a field.
    Nested,
    /// No scroll of its own: a virtual list of [`ROWS`] 20-point fields.
    List,
    /// [`Self::Fields`] in a scroll with a chassis: the port is inset.
    Chassis,
    /// Eight 40-point-wide fields in a row, scrolled across.
    Row,
    /// A field, a 60-point field, an inner scroll 60 tall over a 70-point
    /// field and a 20-point one, then a field.
    NestedTall,
    /// An inner scroll 60 tall over [`INNER`] first, then a 60-point field
    /// and a 20-point one.
    NestedHigh,
}

/// The list's rows.
const ROWS: u32 = 100;

thread_local! {
    /// The list's fields by position, the last mount last.
    static LISTED: RefCell<Vec<(u32, NodeId)>> = const { RefCell::new(Vec::new()) };
}

/// The list's row at `position`: a field.
fn list_row(ui: &mut Ui<'_>, position: u32, (): ()) {
    let node = ui.add(Field(20.0).key(u64::from(position)));
    LISTED.with_borrow_mut(|rows| rows.push((position, node.expect("a mount"))));
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    outer: StateId<ScrollState>,
    inner: StateId<ScrollState>,
    list: StateId<ListState>,
    content: Content,
    names: ByPtr<Names>,
}

fn clicked(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| page.clicks.edit(marks, |n| *n += 1));
}

impl PageView {
    fn named(&self, name: &'static str, node: Option<NodeId>) {
        self.names
            .lock()
            .unwrap()
            .insert(name, node.expect("a mount"));
    }

    fn field(&self, ui: &mut Ui<'_>, name: &'static str, h: f32) {
        self.named(name, ui.add(Field(h).key(id(name))));
    }
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let view = SizedBox::fixed(Size::new(200.0, VIEW));
        if self.content == Content::List {
            ui.sized(view).show(|ui| {
                ui.list(List::of(self.list)).row(list_row, ()).show();
            });
            return;
        }
        ui.sized(view).show(|ui| {
            let scroll = ui.scroll(self.outer);
            let scroll = match self.content {
                Content::Row => scroll.horizontal(),
                Content::Chassis => scroll.chassis(Elevation::Sunken),
                _ => scroll,
            };
            scroll.show(|ui| match self.content {
                Content::Fields | Content::Chassis => {
                    ui.column().gap(0.0).show(|ui| {
                        for name in FIELDS {
                            self.field(ui, name, 20.0);
                        }
                    });
                }
                Content::Row => {
                    ui.row().gap(0.0).show(|ui| {
                        for name in FIELDS {
                            self.field(ui, name, 20.0);
                        }
                    });
                }
                Content::NestedHigh => {
                    ui.column().gap(0.0).show(|ui| {
                        let inner = SizedBox::fixed(Size::new(180.0, 60.0));
                        ui.sized(inner).show(|ui| {
                            ui.scroll(self.inner).show(|ui| {
                                ui.column().gap(0.0).show(|ui| {
                                    for name in INNER {
                                        self.field(ui, name, 20.0);
                                    }
                                });
                            });
                        });
                        self.field(ui, "a", 60.0);
                        self.field(ui, "b", 20.0);
                    });
                }
                Content::NestedTall => {
                    ui.column().gap(0.0).show(|ui| {
                        self.field(ui, "f0", 20.0);
                        self.field(ui, "f1", 60.0);
                        let inner = SizedBox::fixed(Size::new(180.0, 60.0));
                        ui.sized(inner).show(|ui| {
                            ui.scroll(self.inner).show(|ui| {
                                ui.column().gap(0.0).show(|ui| {
                                    self.field(ui, "tall", 70.0);
                                    self.field(ui, "i1", 20.0);
                                });
                            });
                        });
                        self.field(ui, "f7", 20.0);
                    });
                }
                Content::List => {}
                Content::Scope => {
                    ui.focus_scope(FocusScope::column()).show(|ui| {
                        for name in FIELDS {
                            let button = Button::new(Action::new(self.st, (), clicked));
                            self.named(name, ui.add(button.key(id(name))));
                        }
                    });
                }
                Content::Tall => {
                    ui.column().gap(0.0).show(|ui| {
                        self.field(ui, "f0", 20.0);
                        self.field(ui, "tall", 150.0);
                        self.field(ui, "f7", 20.0);
                    });
                }
                Content::Nested => {
                    ui.column().gap(0.0).show(|ui| {
                        self.field(ui, "f0", 20.0);
                        self.field(ui, "f1", 60.0);
                        let inner = SizedBox::fixed(Size::new(180.0, 60.0));
                        ui.sized(inner).show(|ui| {
                            ui.scroll(self.inner).show(|ui| {
                                ui.column().gap(0.0).show(|ui| {
                                    for name in INNER {
                                        self.field(ui, name, 20.0);
                                    }
                                });
                            });
                        });
                        self.field(ui, "f7", 20.0);
                    });
                }
            });
        });
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    outer: StateId<ScrollState>,
    inner: StateId<ScrollState>,
    list: StateId<ListState>,
    names: Names,
}

impl Window {
    fn new(content: Content) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let (themes, st, outer, inner, list) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                clicks: cx.local(0),
            });
            let outer = lease.insert_state(ScrollState::new);
            let inner = lease.insert_state(ScrollState::new);
            let list =
                lease.insert_state(|cx| ListState::at(cx, ROWS, 20.0, 0.0, ListPos::default()));
            (themes, st, outer, inner, list)
        };
        let names = Names::default();
        let view = PageView {
            st,
            outer,
            inner,
            list,
            content,
            names: ByPtr::new(Arc::clone(&names)),
        };
        let mut window = Self {
            phases: unrooted.root(AppRoot::new(themes, view)),
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            outer,
            inner,
            list,
            names,
        };
        window.settle();
        window
    }

    /// Two frames, each with its re-test, as a window runs them.
    fn settle(&mut self) {
        for _ in 0..2 {
            self.phases.frame(false, &mut self.delta);
            self.delta.reset();
            let now = Instant::now();
            self.phases.rehover(now);
            self.phases.dispatch(&mut self.pending, now);
        }
    }

    fn node(&self, name: &str) -> NodeId {
        self.names.lock().unwrap()[name]
    }

    /// The name of the focused node.
    fn focused(&self) -> Option<&'static str> {
        let focus = self.phases.focused()?;
        let names = self.names.lock().unwrap();
        names
            .iter()
            .find(|(_, node)| **node == focus)
            .map(|(name, _)| *name)
    }

    /// The focus after `key` with `modifiers`, pressed and let go.
    fn key_with(&mut self, key: NamedKey, modifiers: Modifiers) -> Option<&'static str> {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers,
                text: Text::EMPTY,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
        self.focused()
    }

    fn key(&mut self, key: NamedKey) -> Option<&'static str> {
        self.key_with(key, Modifiers::NONE)
    }

    fn offset(&mut self, scroll: StateId<ScrollState>) -> f32 {
        ScrollState::shown_offset(&self.phases.lease(), scroll, ScrollAxes::Both)[1]
    }

    fn offset_x(&mut self, scroll: StateId<ScrollState>) -> f32 {
        ScrollState::shown_offset(&self.phases.lease(), scroll, ScrollAxes::Both)[0]
    }

    /// The focus after `n` Tabs pressed and let go in one dispatch.
    fn tabs(&mut self, n: usize) -> Option<&'static str> {
        for _ in 0..n {
            for pressed in [true, false] {
                self.pending.push(Input::Key {
                    key: Key::Named(NamedKey::Tab),
                    code: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                    text: Text::EMPTY,
                    command: None,
                    stamp: Stamp::at(Instant::now()),
                });
            }
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
        self.focused()
    }

    /// `node`'s rect in the window as drawn: its ancestors' rects, less
    /// the offsets of the ports it is in.
    fn drawn(&mut self, node: NodeId) -> [f32; 4] {
        let [_, _, w, h] = self.phases.rect(node).expect("laid out");
        let ups: Vec<NodeId> = self.phases.nodes().ancestors(node).collect();
        let ports = self.ports();
        let (mut x, mut y) = (0.0, 0.0);
        for up in ups {
            let rect = self.phases.rect(up).expect("laid out");
            x += rect[0];
            y += rect[1];
            if up != node
                && let Some(k) = ports.iter().position(|&port| port == up)
            {
                let scroll = if k == 0 { self.outer } else { self.inner };
                y -= self.offset(scroll);
            }
        }
        [x, y, w, h]
    }

    /// The ports, outer first.
    fn ports(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut found = Vec::new();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if self.phases.body::<ScrollPortBody>(node).is_some() {
                found.push(node);
            }
            let kids: Vec<NodeId> = nodes.children(node).expect("mounted").into_iter().collect();
            stack.extend(kids.into_iter().rev());
        }
        found
    }

    /// Whether `name` shows whole inside every port it is in.
    fn shows(&mut self, name: &str) -> bool {
        let node = self.node(name);
        let [_, y, _, h] = self.drawn(node);
        let ups: Vec<NodeId> = self.phases.nodes().ancestors(node).skip(1).collect();
        for port in self.ports().into_iter().filter(|port| ups.contains(port)) {
            let [_, py, _, ph] = self.drawn(port);
            if y < py - 0.01 || y + h > py + ph + 0.01 {
                return false;
            }
        }
        true
    }
}

/// Tab past the bottom of the view scrolls the least that shows the new
/// focus, at the bottom edge; Shift-Tab back past the top shows it at the
/// top edge; a focus already in view moves nothing.
#[test]
fn tab_scrolls_the_least_that_shows_the_focus() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Fields);
    let port = w.drawn(w.ports()[0]);
    let bottom = port[1] + port[3];
    let bottom_edge = |w: &mut Window, name: &str| {
        let [_, y, _, h] = w.drawn(w.node(name));
        (y + h - bottom).abs() < 0.01
    };
    let top_edge = |w: &mut Window, name: &str| {
        let [_, y, ..] = w.drawn(w.node(name));
        (y - port[1]).abs() < 0.01
    };
    for name in &FIELDS[..4] {
        assert_eq!(w.key(Tab), Some(*name));
        assert_eq!(w.offset(w.outer), 0.0, "{name} is in view");
    }
    // f4 is cut by the view: the least move shows it at the bottom edge.
    for name in &FIELDS[4..] {
        assert_eq!(w.key(Tab), Some(*name));
        assert!(w.shows(name) && bottom_edge(&mut w, name), "{name}");
    }
    let end = w.offset(w.outer);
    assert_eq!(end, 8.0 * 20.0 - VIEW);
    for name in ["f6", "f5", "f4"] {
        assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some(name));
        assert_eq!(w.offset(w.outer), end, "{name} is in view");
    }
    for name in ["f3", "f2", "f1", "f0"] {
        assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some(name));
        assert!(w.shows(name) && top_edge(&mut w, name), "{name}");
    }
    assert_eq!(w.offset(w.outer), 0.0);
}

/// A column scope of buttons taller than the view: Down moves the focus
/// past the bottom and the scroll follows it, Up back to the top.
#[test]
fn a_scope_of_buttons_follows_its_arrows() {
    use NamedKey::{ArrowDown, ArrowUp, Tab};
    let mut w = Window::new(Content::Scope);
    assert_eq!(w.key(Tab), Some("f0"));
    for name in &FIELDS[1..] {
        assert_eq!(w.key(ArrowDown), Some(*name));
        assert!(w.shows(name), "{name}");
    }
    assert!(w.offset(w.outer) > 0.0, "the scope is taller than the view");
    for name in FIELDS[..7].iter().rev() {
        assert_eq!(w.key(ArrowUp), Some(*name));
        assert!(w.shows(name), "{name}");
    }
    assert_eq!(w.offset(w.outer), 0.0);
}

/// A control taller than the view shows its top.
#[test]
fn a_control_taller_than_the_view_shows_its_top() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Tall);
    assert_eq!(w.key(Tab), Some("f0"));
    assert_eq!(w.key(Tab), Some("tall"));
    let [_, y, ..] = w.drawn(w.node("tall"));
    let port = w.drawn(w.ports()[0]);
    assert!((y - port[1]).abs() < 0.01, "its top at the top edge");
    assert_eq!(w.key(Tab), Some("f7"));
    assert!(w.shows("f7"));
}

/// A scroll in a scroll: the inner shows its field first, then the outer
/// shows the field where the inner's move left it, cut to the inner's view.
/// The outer is 90 tall over f0 (20), f1 (60), the inner (60, over six
/// 20-point fields) and f7 (20); each offset is the least move.
#[test]
fn a_scroll_in_a_scroll_moves_both() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Nested);
    assert_eq!(w.key(Tab), Some("f0"));
    assert_eq!(w.key(Tab), Some("f1"));
    // [outer, inner] after each Tab: i0 to i2 are in the inner's view and
    // below the outer's; i3 to i5 move the inner, and show in the outer.
    let at = [
        ("i0", [10.0, 0.0]),
        ("i1", [30.0, 0.0]),
        ("i2", [50.0, 0.0]),
        ("i3", [50.0, 20.0]),
        ("i4", [50.0, 40.0]),
        ("i5", [50.0, 60.0]),
        ("f7", [70.0, 60.0]),
    ];
    for (name, [outer, inner]) in at {
        assert_eq!(w.key(Tab), Some(name));
        assert!(w.shows(name), "{name}");
        assert_eq!(
            [w.offset(w.outer), w.offset(w.inner)],
            [outer, inner],
            "{name}"
        );
    }
}

/// A virtual list: Tab past the view's bottom moves the list through its
/// own model, which mounts the rows after it, so Tab walks on down its rows
/// and each shows when focused.
#[test]
fn tab_walks_down_a_virtual_list() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::List);
    let list = w.list;
    for p in 0..30_u32 {
        w.key(Tab);
        let focus = w.phases.focused().expect("a focus");
        let row = LISTED.with_borrow(|rows| {
            rows.iter()
                .rev()
                .find(|row| row.1 == focus)
                .map(|row| row.0)
        });
        assert_eq!(row, Some(p), "Tab {p}");
        let lease = w.phases.lease();
        let pos = lease.state(list).expect("the list").pos(&lease);
        // The view shows 4.5 rows from `pos`.
        assert!(pos.row <= p && p < pos.row + 5, "row {p} at {pos:?}");
    }
}

/// Across: Tab past the right edge shows the field at the right edge,
/// Shift-Tab past the left edge at the left edge.
#[test]
fn a_scroll_across_shows_the_focus_on_its_axis() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Row);
    let forth = [0.0, 0.0, 0.0, 0.0, 0.0, 40.0, 80.0, 120.0];
    for (name, at) in FIELDS.into_iter().zip(forth) {
        assert_eq!(w.key(Tab), Some(name));
        assert_eq!(
            [w.offset_x(w.outer), w.offset(w.outer)],
            [at, 0.0],
            "{name}"
        );
    }
    let back = [120.0, 120.0, 120.0, 120.0, 80.0, 40.0, 0.0];
    for (name, at) in FIELDS[..7].iter().rev().zip(back) {
        assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some(*name));
        assert_eq!(w.offset_x(w.outer), at, "{name}");
    }
}

/// A chassis insets the port in the frame: the fields still show whole,
/// at the port's edges.
#[test]
fn a_chassis_inset_port_shows_the_focus_at_its_edges() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Chassis);
    let port = w.drawn(w.ports()[0]);
    assert!(
        port[0] > 0.0 && port[1] > 0.0,
        "the chassis insets the port"
    );
    for name in FIELDS {
        assert_eq!(w.key(Tab), Some(name));
        assert!(w.shows(name), "{name}");
    }
    let [_, y, _, h] = w.drawn(w.node("f7"));
    let bottom = port[1] + port[3];
    assert!((y + h - bottom).abs() < 0.01, "f7 at the bottom edge");
    for name in FIELDS[..7].iter().rev() {
        assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some(*name));
        assert!(w.shows(name), "{name}");
    }
    let [_, y, ..] = w.drawn(w.node("f0"));
    assert!((y - port[1]).abs() < 0.01, "f0 at the top edge");
    assert_eq!(w.offset(w.outer), 0.0);
}

/// A field taller than the inner view: the inner shows its top, and the
/// outer shows what the inner shows of it (the inner's view, 60 tall), not
/// the whole 70.
#[test]
fn an_inner_scroll_hands_on_only_what_it_shows() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::NestedTall);
    assert_eq!(w.key(Tab), Some("f0"));
    assert_eq!(w.key(Tab), Some("f1"));
    let at = [
        ("tall", [50.0, 0.0]),
        ("i1", [50.0, 30.0]),
        ("f7", [70.0, 30.0]),
    ];
    for (name, [outer, inner]) in at {
        assert_eq!(w.key(Tab), Some(name));
        assert_eq!(
            [w.offset(w.outer), w.offset(w.inner)],
            [outer, inner],
            "{name}"
        );
    }
}

/// The inner scroll hands on the rect where its move put it: from below,
/// Shift-Tab into the inner's last field moves the inner to show it at its
/// bottom edge, and the outer, which shows only the inner's lower part,
/// then moves up to that edge's field (not to where the field sat before
/// the inner moved, past the inner's view).
#[test]
fn an_inner_scroll_hands_on_the_rect_where_it_moved_it() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::NestedHigh);
    assert_eq!(w.key(Tab), Some("i0"));
    assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some("b"));
    assert_eq!([w.offset(w.outer), w.offset(w.inner)], [50.0, 0.0]);
    assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some("a"));
    assert_eq!([w.offset(w.outer), w.offset(w.inner)], [50.0, 0.0]);
    assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some("i5"));
    assert_eq!([w.offset(w.outer), w.offset(w.inner)], [40.0, 60.0]);
    assert!(w.shows("i5"));
}

/// Two Tabs in one dispatch, before a frame: both reveals read the drawn
/// layout, so the second moves from where the first's move would have put
/// it, and over-scrolls by the first (40, where 30 is the least that shows
/// f5). The focus still shows. This pins today's result: a model that
/// gives the offset it drew could correct it.
#[test]
fn two_tabs_before_a_frame_compose_on_the_drawn_layout() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Fields);
    for name in &FIELDS[..4] {
        assert_eq!(w.key(Tab), Some(*name));
    }
    assert_eq!(w.tabs(2), Some("f5"));
    assert!(w.shows("f5"));
    assert_eq!(w.offset(w.outer), 40.0);
}

/// A click focuses a field the view cuts: it stays where it is.
#[test]
fn a_pointer_focus_moves_nothing() {
    let mut w = Window::new(Content::Fields);
    assert!(!w.shows("f4"), "the view cuts f4");
    let [x, y, ..] = w.drawn(w.node("f4"));
    let at = Point::new(x + 5.0, y + 5.0);
    let stamp = Stamp::at(Instant::now());
    w.pending.push(Input::Move { at, stamp });
    for down in [true, false] {
        let press = if down {
            Input::Down {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            }
        } else {
            Input::Up {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            }
        };
        w.pending.push(press);
    }
    w.phases.dispatch(&mut w.pending, Instant::now());
    w.settle();
    assert_eq!(w.focused(), Some("f4"));
    assert_eq!(w.offset(w.outer), 0.0, "a pointer's focus reveals nothing");
}

/// Once warm, a Tab that scrolls allocates nothing.
#[test]
fn a_reveal_allocates_nothing_once_warm() {
    use NamedKey::Tab;
    let mut w = Window::new(Content::Fields);
    assert_eq!(w.key(Tab), Some("f0"));
    // f0 to f7 and back: the view moves down to the end and back up to 0.
    let lap = |w: &mut Window| -> f32 {
        let mut most = 0.0_f32;
        for _ in 1..FIELDS.len() {
            w.key(Tab);
            most = most.max(w.offset(w.outer));
        }
        for _ in 1..FIELDS.len() {
            w.key_with(Tab, Modifiers::SHIFT);
        }
        most
    };
    lap(&mut w);
    lap(&mut w);
    let before = Snapshot::now();
    let most = lap(&mut w);
    let allocs = Snapshot::now().since(before).allocs();
    assert_eq!(allocs, 0, "a warm lap of reveals allocated");
    assert_eq!(
        most,
        8.0 * 20.0 - VIEW,
        "positive control: the lap scrolled"
    );
    assert_eq!((w.focused(), w.offset(w.outer)), (Some("f0"), 0.0));
}
