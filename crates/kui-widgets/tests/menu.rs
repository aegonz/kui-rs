//! The menu list (design 1.4 §5.2, §5.5; E2a's tests): the highlight
//! follows the pointer or the keys at one row write a step, a pick hands
//! the value on and closes, a long menu scrolls to every row, and an equal
//! list built again draws nothing.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button, Command, Event, Handled, Input, Key, Modifiers, NamedKey, Pass, Pending, Point, Stamp,
    Text, WheelPhase,
};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, EventCx, MEASURE, MeasureCx, PAINT, PLACE, PROPS,
    PaintCx, Phases, PlaceCx, Rd, StateId, TextConfig, lane,
};
use kui_core::visits::{LANES, Visits};
use kui_records::{DeltaCapacity, DeltaFlags, FrameDelta, RowLocal};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_types::{Modifiers as KeyModifiers, Shortcut};
use kui_widgets::menu::{
    CHECK_COLUMN, END_PADDING, INSET, ITEM_HEIGHT, KeyRules, MenuButton, MenuItem, MenuItems,
    MenuList, RowMask, SHORTCUT_GAP, TRAIL, shortcut_text,
};
use kui_widgets::popup::Anchor;
use kui_widgets::{
    AppRoot, Button as PushButton, Component, Lay, Popover, Popup, PopupState, Ui, Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 256,
    runs: 2048,
    edits: 256,
    ids: 256,
};

kui_core::state! {
    struct Page {
        menu: Local<PopupState>,
        /// The values picked, in order.
        picked: Local<Vec<u32>>,
        /// Which list the menu shows: 0 the first, 1 the second.
        list: Local<u8>,
        /// A row the page turns off while the menu is open: 0 none.
        off: Local<u8>,
        /// The page takes its menu button away.
        gone: Local<bool>,
    }
}

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn press(_cx: &mut ActionCx<'_>, _st: StateId<Page>, (): (), (): ()) {}

fn open_menu(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| page.menu.edit(marks, PopupState::open));
}

fn pick(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), value: u32) {
    cx.update(st, |page, marks| {
        page.picked.edit(marks, |picked| picked.push(value))
    });
}

/// `n` items, a separator after every fifth, the value of row `i` its
/// item's number.
fn items(n: u32) -> MenuItems<u32> {
    let mut rows = Vec::new();
    for i in 0..n {
        if i > 0 && i % 5 == 0 {
            rows.push(MenuItem::separator());
        }
        rows.push(MenuItem::new(LABELS[i as usize % LABELS.len()], i));
    }
    MenuItems::new(rows)
}

const LABELS: [&str; 6] = [
    "Open",
    "Save as copy",
    "Close",
    "Rename",
    "Move to trash",
    "Share",
];

thread_local! {
    /// The probes mounted, by name, in mount order.
    static NODES: RefCell<Vec<(&'static str, NodeId)>> = const { RefCell::new(Vec::new()) };
    /// The keys the hotkey probe heard: its pass, the character, and
    /// whether the focus took text.
    static HEARD: RefCell<Vec<(Pass, char, bool)>> = const { RefCell::new(Vec::new()) };
    /// The keys the hotkey probe handled.
    static FIRED: RefCell<Vec<char>> = const { RefCell::new(Vec::new()) };
    /// The menu commands the hotkey probe heard, by their pass.
    static COMMANDS: RefCell<Vec<Pass>> = const { RefCell::new(Vec::new()) };
}

fn note(name: &'static str, node: Option<NodeId>) {
    if let Some(node) = node {
        NODES.with_borrow_mut(|nodes| nodes.push((name, node)));
    }
}

fn node(name: &str) -> NodeId {
    NODES.with_borrow(|nodes| {
        let named = nodes.iter().rev().find(|node| node.0 == name);
        named.expect("named").1
    })
}

fn heard() -> Vec<(Pass, char, bool)> {
    HEARD.with_borrow_mut(std::mem::take)
}

fn fired() -> Vec<char> {
    FIRED.with_borrow_mut(std::mem::take)
}

fn commands() -> Vec<Pass> {
    COMMANDS.with_borrow_mut(std::mem::take)
}

/// A 60 x 30 leaf with `flags`. As the window's hotkey node
/// (`NodeFlags::HOTKEYS`, preempting when `preempt`), it records each
/// character it hears; it handles Command-K when it preempts, and a plain
/// character while the focus does not take text, as an app's one-letter
/// shortcut does, at the last stop or preempting. It records each menu command it hears,
/// and handles none.
#[derive(PartialEq)]
struct Probe {
    flags: NodeFlags,
    preempt: bool,
}

struct ProbeBody;

impl Body for ProbeBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(60.0, 30.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Command { .. } = event {
            let pass = cx.pass();
            COMMANDS.with_borrow_mut(|commands| commands.push(pass));
            return Handled::No;
        }
        let Event::Key {
            key: Key::Character(c),
            pressed: true,
            modifiers,
            ..
        } = *event
        else {
            return Handled::No;
        };
        let (pass, takes_text) = (cx.pass(), cx.focus_takes_text());
        HEARD.with_borrow_mut(|heard| heard.push((pass, c, takes_text)));
        let fires = match pass {
            Pass::Preempt => {
                (modifiers == Modifiers::SUPER && c == 'k')
                    || (modifiers == Modifiers::NONE && !takes_text)
            }
            Pass::LastStop => modifiers == Modifiers::NONE && !takes_text,
            _ => false,
        };
        if !fires {
            return Handled::No;
        }
        FIRED.with_borrow_mut(|fired| fired.push(c));
        Handled::Yes
    }
}

impl Widget for Probe {
    type Body = ProbeBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: self.flags,
            hotkeys_preempt: self.preempt,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> ProbeBody {
        ProbeBody
    }
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    lists: [MenuItems<u32>; 2],
    style: StyleId,
    least: f32,
    enabled: RowMask,
    keys_on: Option<usize>,
    /// How far down the list opens scrolled.
    scrolled: f32,
    /// Build an equal first list again at each Build.
    inline: bool,
    /// After the anchor: a focusable probe ("after") and the window's
    /// hotkey probe ("hotkeys"), preempting when `Some(true)`.
    probes: Option<bool>,
    /// A [`MenuButton`] of the first list ("menu button") in place of the
    /// anchor and its pop-up.
    button: bool,
    /// With `button`: a focusable probe before it ("before", in a column of
    /// its own) and one after it ("after").
    flanked: bool,
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.st);
        let menu = *ui.read(&page.menu);
        let which = *ui.read(&page.list);
        let off = *ui.read(&page.off);
        let gone = *ui.read(&page.gone);
        let enabled = if off == 0 {
            self.enabled
        } else {
            self.enabled.with(usize::from(off), false)
        };
        ui.column().show(|ui| {
            if self.button {
                let flank = || Probe {
                    flags: NodeFlags::FOCUSABLE,
                    preempt: false,
                };
                if self.flanked {
                    ui.column().show(|ui| note("before", ui.add(flank())));
                }
                if !gone {
                    let pick = Action::new(self.st, (), pick);
                    let button = MenuButton::new("Actions", &self.lists[0], self.style, pick);
                    note("menu button", ui.add(button.enabled(enabled)));
                }
                if self.flanked {
                    note("after", ui.add(flank()));
                }
                return;
            }
            let Some(anchor) = ui.add(PushButton::new(Action::new(self.st, (), press))) else {
                return;
            };
            note("anchor", Some(anchor));
            if let Some(preempt) = self.probes {
                let after = Probe {
                    flags: NodeFlags::FOCUSABLE,
                    preempt: false,
                };
                note("after", ui.add(after));
                let hotkeys = Probe {
                    flags: NodeFlags::HOTKEYS,
                    preempt,
                };
                note("hotkeys", ui.add(hotkeys));
            }
            let closed = PopupState::closer(Page::menu(self.st));
            ui.popup(&menu, Popup::menu(Anchor::node(anchor), closed))
                .show(|ui| {
                    ui.popover(Popover::new().padding(EdgeInsets::ZERO))
                        .show(|ui| {
                            let fresh;
                            let items = if self.inline && which == 0 {
                                fresh = items(12);
                                &fresh
                            } else {
                                &self.lists[usize::from(which)]
                            };
                            let mut list =
                                MenuList::new(items, self.style, Action::new(self.st, (), pick))
                                    .enabled(enabled)
                                    .least_width(self.least)
                                    .scrolled(self.scrolled);
                            if let Some(row) = self.keys_on {
                                list = list.keys_on(row);
                            }
                            ui.add(list);
                        });
                });
        });
    }
}

/// What a window's frames wrote to its rows, as a renderer keeps them.
#[derive(Default)]
struct RowMirror {
    rows: BTreeMap<u32, RowLocal>,
}

impl RowMirror {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) {
            self.rows.clear();
        }
        for &id in delta.removed_rows() {
            self.rows.remove(&id.index());
        }
        for write in delta.rows() {
            self.rows.insert(write.id.index(), write.row);
        }
    }
}

struct Options {
    lists: [MenuItems<u32>; 2],
    height: u32,
    least: f32,
    enabled: RowMask,
    keys_on: Option<usize>,
    scrolled: f32,
    inline: bool,
    probes: Option<bool>,
    /// A menu button in place of the anchor ([`PageView::button`]).
    button: bool,
    /// Focusable probes either side of the menu button
    /// ([`PageView::flanked`]).
    flanked: bool,
    /// The window's one text style's size.
    font_size: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            lists: [items(12), items(12)],
            height: 600,
            least: 0.0,
            enabled: RowMask::ALL,
            keys_on: None,
            scrolled: 0.0,
            inline: false,
            probes: None,
            button: false,
            flanked: false,
            font_size: 13.0,
        }
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    mirror: RowMirror,
    st: StateId<Page>,
    /// Set by [`Self::open`]: the next frame that writes one row and no
    /// segment names the highlight's row.
    armed: bool,
    /// The highlight's row.
    highlight_row: Option<u32>,
}

impl Window {
    fn new(options: Options) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(&TextStyle::default().font_size(options.font_size));
        let cfg = Config {
            text: Some(TextConfig::new(library(), styles)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(400, options.height, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                menu: cx.local(PopupState::new()),
                picked: cx.local(Vec::new()),
                list: cx.local(0),
                off: cx.local(0),
                gone: cx.local(false),
            });
            (themes, st)
        };
        let view = PageView {
            st,
            lists: options.lists,
            style,
            least: options.least,
            enabled: options.enabled,
            keys_on: options.keys_on,
            scrolled: options.scrolled,
            inline: options.inline,
            probes: options.probes,
            button: options.button,
            flanked: options.flanked,
        };
        let mut window = Self {
            phases: unrooted.root(AppRoot::new(themes, view)),
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            mirror: RowMirror::default(),
            st,
            armed: false,
            highlight_row: None,
        };
        window.settle();
        window
    }

    /// One frame and its re-test, as a window runs them; its visits.
    fn frame(&mut self) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.mirror.apply(&self.delta);
        if self.armed && self.delta.rows().len() == 1 && self.delta.segments().is_empty() {
            self.highlight_row = Some(self.delta.rows()[0].id.index());
            self.armed = false;
        }
        let visits = self.phases.visits().since(before);
        let now = Instant::now();
        self.phases.rehover(now);
        self.phases.dispatch(&mut self.pending, now);
        visits
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.frame();
        }
    }

    /// Open the menu and settle; the rows' node, which has the focus.
    fn open(&mut self) -> NodeId {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| page.menu.edit(marks, PopupState::open));
        self.settle();
        self.armed = true;
        let rows = self.phases.focused().expect("the open menu has the focus");
        let flags = self.phases.nodes().node(rows).expect("mounted").flags();
        assert!(
            flags.contains(NodeFlags::TEXT_ENTRY | NodeFlags::KEYS | NodeFlags::POINTER),
            "the rows' node takes keys, pointer and text: {flags:?}"
        );
        rows
    }

    fn is_open(&mut self) -> bool {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .is_some_and(|page| page.menu.get(&lease).is_open())
    }

    fn picked(&mut self) -> Vec<u32> {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .map(|page| page.picked.get(&lease).clone())
            .unwrap_or_default()
    }

    fn stamp() -> Stamp {
        Stamp::at(Instant::now())
    }

    fn push(&mut self, input: Input) {
        self.pending.push(input);
    }

    fn dispatch(&mut self) {
        self.phases.dispatch(&mut self.pending, Instant::now());
    }

    fn key_input(key: NamedKey, pressed: bool, modifiers: Modifiers) -> Input {
        Input::Key {
            key: Key::Named(key),
            code: None,
            pressed,
            repeat: false,
            modifiers,
            text: Text::EMPTY,
            command: None,
            stamp: Self::stamp(),
        }
    }

    /// A menu's `command`, a held chord's repeat when `repeat`.
    fn command(command: Command, repeat: bool) -> Input {
        Input::Command {
            command,
            text: Text::EMPTY,
            seen: 0,
            repeat,
            stamp: Self::stamp(),
        }
    }

    /// A primary press (`pressed`) or release at `at`.
    fn button(at: Point, pressed: bool) -> Input {
        let (button, modifiers, stamp) = (Button::Primary, Modifiers::NONE, Self::stamp());
        if pressed {
            Input::Down {
                button,
                at,
                modifiers,
                stamp,
            }
        } else {
            Input::Up {
                button,
                at,
                modifiers,
                stamp,
            }
        }
    }

    /// A wheel of `dy` points (negative: the list moves up).
    fn wheel(dy: f32) -> Input {
        Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: Self::stamp(),
        }
    }

    /// Press and release `key`, then a frame.
    fn key(&mut self, key: NamedKey) -> Visits {
        self.push(Self::key_input(key, true, Modifiers::NONE));
        self.push(Self::key_input(key, false, Modifiers::NONE));
        self.dispatch();
        self.frame()
    }

    fn move_to(&mut self, at: Point) {
        self.push(Input::Move {
            at,
            stamp: Self::stamp(),
        });
    }

    /// Press and release the character `c` with `modifiers` (a plain one
    /// types itself), then a frame.
    fn char_key(&mut self, c: char, modifiers: Modifiers) {
        for pressed in [true, false] {
            let text = if pressed && modifiers == Modifiers::NONE {
                self.pending.text(c.encode_utf8(&mut [0; 4]))
            } else {
                Text::EMPTY
            };
            self.push(Input::Key {
                key: Key::Character(c),
                code: None,
                pressed,
                repeat: false,
                modifiers,
                text,
                command: None,
                stamp: Self::stamp(),
            });
        }
        self.dispatch();
        self.frame();
    }

    /// Press and release `key`, typing `text`, stamped `at` (the key's own
    /// time, which type-ahead reads), then a frame.
    fn type_at(&mut self, key: Key, text: &str, at: Instant) {
        for pressed in [true, false] {
            let text = if pressed {
                self.pending.text(text)
            } else {
                Text::EMPTY
            };
            self.push(Input::Key {
                key,
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text,
                command: None,
                stamp: Stamp::at(at),
            });
        }
        self.dispatch();
        self.frame();
    }

    /// `key`'s press (a repeat when `repeat`) or release, with no modifier.
    fn key_event(key: NamedKey, pressed: bool, repeat: bool) -> Input {
        let mut input = Self::key_input(key, pressed, Modifiers::NONE);
        if let Input::Key { repeat: r, .. } = &mut input {
            *r = repeat;
        }
        input
    }

    /// The menu button's own button: the node under its component.
    fn menu_button(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let children = nodes.children(node("menu button")).expect("mounted");
        children.first().expect("its button")
    }

    /// The menu button's button focused, settled.
    fn focus_menu_button(&mut self) -> NodeId {
        let button = self.menu_button();
        self.phases.lease().focus(Some(button));
        self.dispatch();
        self.settle();
        assert_eq!(self.phases.focused(), Some(button));
        button
    }

    /// Whether a pop-up is mounted at all, closing or not.
    fn popup_mounted(&self) -> bool {
        self.phases.nodes().roots().iter().nth(1).is_some()
    }

    /// Whether a pop-up is up and not closing.
    fn popup_up(&self) -> bool {
        let nodes = self.phases.nodes();
        nodes.roots().iter().skip(1).any(|root| {
            nodes
                .node(root)
                .is_some_and(|root| !root.flags().contains(NodeFlags::INERT))
        })
    }

    /// A primary press and release at `at`, then a frame.
    fn click_at(&mut self, at: Point) {
        self.move_to(at);
        for pressed in [true, false] {
            self.push(if pressed {
                Input::Down {
                    button: Button::Primary,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: Self::stamp(),
                }
            } else {
                Input::Up {
                    button: Button::Primary,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: Self::stamp(),
                }
            });
        }
        self.dispatch();
        self.frame();
    }

    /// `node`'s origin in the window: its and its ancestors' offsets, and
    /// the offsets its ancestors give their children.
    fn origin(&self, node: NodeId) -> Point {
        origin_in(&self.phases, node)
    }

    /// The port the rows sit in, and its rectangle in the window.
    fn port(&self, rows: NodeId) -> (Point, f32) {
        let port = self
            .phases
            .nodes()
            .ancestors(rows)
            .nth(1)
            .expect("in a port");
        let [_, _, _, h] = self.phases.rect(port).expect("mounted");
        (self.origin(port), h)
    }

    /// How far the rows are scrolled: the port's top less theirs.
    fn offset(&self, rows: NodeId) -> f32 {
        let (port, _) = self.port(rows);
        port.y - self.origin(rows).y
    }

    /// The middle of the scroll bar's grip beside the rows: the node under
    /// their scroll view, out of their port, that takes the pointer.
    fn grip(&self, rows: NodeId) -> Point {
        let nodes = self.phases.nodes();
        let port = nodes.ancestors(rows).nth(1).expect("in a port");
        let view = nodes.ancestors(port).nth(1).expect("in a scroll view");
        let grip = nodes
            .preorder(view)
            .expect("mounted")
            .find(|&id| {
                id != view
                    && !nodes.ancestors(id).any(|up| up == port)
                    && nodes
                        .node(id)
                        .is_some_and(|node| node.flags().contains(NodeFlags::POINTER))
            })
            .expect("a grip");
        let [_, _, w, h] = self.phases.rect(grip).expect("mounted");
        assert!(w < 40.0, "a strip beside the rows: {w}");
        let at = self.origin(grip);
        Point::new(at.x + 0.5 * w, at.y + 0.5 * h)
    }

    /// Where the highlight is: its row's top in the list, or none when it
    /// is see-through (or has not moved since the opening).
    fn highlight(&self, _rows: NodeId) -> Option<f32> {
        let row = self.mirror.rows.get(&self.highlight_row?)?;
        (row.opacity > 0.0).then_some(row.affine[2][1])
    }
}

const fn counts(visits: Visits) -> [u64; 5] {
    [
        visits.lane(BUILD),
        visits.lane(MEASURE),
        visits.lane(PLACE),
        visits.lane(PAINT),
        visits.lane(PROPS),
    ]
}

/// Row `index`'s top in the list of [`items`]: its separators counted.
fn top_of(index: u32) -> f32 {
    #[allow(clippy::cast_precision_loss, reason = "small numbers")]
    let separators = (index / 5) as f32;
    #[allow(clippy::cast_precision_loss, reason = "small numbers")]
    let rows = index as f32;
    END_PADDING + rows * ITEM_HEIGHT + separators * kui_widgets::menu::SEPARATOR_HEIGHT
}

/// E2a-2 (M2): a pointer step to another row is the highlight's Props and
/// one row write; moves inside one row mark nothing; leaving the port
/// hides the highlight.
#[test]
fn a_hover_step_is_one_props_and_one_row_write() {
    let mut w = Window::new(Options::default());
    let rows = w.open();
    assert_eq!(
        w.highlight(rows),
        None,
        "nothing highlighted at the opening"
    );
    let (port, _) = w.port(rows);
    let at = |index: u32, dy: f32| Point::new(port.x + 40.0, port.y + top_of(index) + dy);
    w.move_to(at(2, 3.0));
    w.dispatch();
    let step = w.frame();
    assert_eq!(counts(step), [0, 0, 0, 0, 1], "{step:?}");
    assert_eq!(w.delta.rows().len(), 1, "one row write");
    assert!(w.delta.segments().is_empty(), "no segment written");
    assert_eq!(w.highlight(rows), Some(top_of(2)));
    w.settle();
    // Forty moves inside row 3: the first marks, the others nothing.
    w.move_to(at(3, 1.0));
    w.dispatch();
    w.frame();
    for i in 0..40 {
        #[allow(clippy::cast_precision_loss, reason = "small numbers")]
        w.move_to(at(3, 1.0 + 0.5 * i as f32));
        w.dispatch();
        let still = w.frame();
        assert_eq!(counts(still), [0; 5], "move {i}: {still:?}");
        assert!(w.delta.rows().is_empty(), "move {i}: no row write");
    }
    assert_eq!(w.highlight(rows), Some(top_of(3)));
    // Out of the window's port: no highlight.
    w.push(Input::Leave {
        stamp: Window::stamp(),
    });
    w.dispatch();
    w.frame();
    assert_eq!(w.highlight(rows), None);
}

/// E2a-4 and the pick: the arrows step over the separator and a disabled
/// row; Enter picks the highlighted row, hands its value on and closes the
/// menu; a second Enter in the same batch picks nothing.
#[test]
fn arrows_step_and_enter_picks_once() {
    let mut w = Window::new(Options {
        enabled: RowMask::ALL.with(6, false),
        ..Options::default()
    });
    let rows = w.open();
    w.key(NamedKey::ArrowDown);
    assert_eq!(
        w.highlight(rows),
        Some(top_of(0)),
        "Down with no highlight: the first"
    );
    for _ in 0..4 {
        w.key(NamedKey::ArrowDown);
    }
    assert_eq!(w.highlight(rows), Some(top_of(4)));
    // Row 6 of the list is item 5 (after the separator): off.
    w.key(NamedKey::ArrowDown);
    assert_eq!(
        w.highlight(rows),
        Some(top_of(6)),
        "the separator and item 5 passed"
    );
    w.key(NamedKey::End);
    assert_eq!(w.highlight(rows), Some(top_of(11)));
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(11)), "no wrap");
    w.key(NamedKey::Home);
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(1)));
    // Two Enters in one batch: one pick.
    for _ in 0..2 {
        w.push(Window::key_input(NamedKey::Enter, true, Modifiers::NONE));
        w.push(Window::key_input(NamedKey::Enter, false, Modifiers::NONE));
    }
    w.dispatch();
    w.settle();
    assert_eq!(w.picked(), [1], "item 1, once");
    assert!(!w.is_open(), "the pick closes the menu");
}

/// E2a-6: a wheel under a resting pointer moves the highlight to the row
/// now under it, and Enter picks that row; also with the wheel and a move
/// in one batch (the move's place is taken under the offset it was
/// hit-tested with), and with a move after the scroll (under the new
/// offset).
#[test]
fn a_wheel_under_a_resting_pointer_then_enter_picks_the_row_under_it() {
    for same_batch in [false, true] {
        let mut w = Window::new(Options {
            lists: [items(40), items(40)],
            height: 300,
            ..Options::default()
        });
        let rows = w.open();
        let (port, port_h) = w.port(rows);
        assert!(port_h < top_of(39), "the list is cut: {port_h}");
        let at = Point::new(port.x + 40.0, port.y + top_of(2) + 3.0);
        w.move_to(at);
        w.dispatch();
        w.settle();
        assert_eq!(w.highlight(rows), Some(top_of(2)));
        // From row 2 to item 5: three rows and the separator before item 5.
        let wheel = top_of(5) - top_of(2);
        w.push(Input::Wheel {
            delta: Point::new(0.0, -wheel),
            phase: WheelPhase::None,
            stamp: Window::stamp(),
        });
        if same_batch {
            w.move_to(Point::new(at.x, at.y + 1.0));
        }
        w.dispatch();
        w.settle();
        let under = w.highlight(rows).expect("a row under the pointer");
        assert!(
            (under - top_of(5)).abs() < 0.5,
            "same batch {same_batch}: the row now under the pointer, {under} vs {}",
            top_of(5)
        );
        // A move inside that row, hit-tested under the new offset: the
        // same row.
        w.move_to(Point::new(at.x, at.y + 2.0));
        w.dispatch();
        w.settle();
        let still = w.highlight(rows).expect("a row under the pointer");
        assert!(
            (still - top_of(5)).abs() < 0.5,
            "same batch {same_batch}: a move in the row keeps it, {still}"
        );
        w.key(NamedKey::Enter);
        w.settle();
        assert_eq!(w.picked(), [5], "same batch {same_batch}");
    }
}

/// E2a-11: a Command or a Control chord, and a menu-bar command, close the
/// menu, pick nothing and go on: the window's hotkey node hears each at
/// its last stop. A modifier key's own press and release, and a held
/// command's repeat (its press came before the menu opened), leave the
/// menu open.
#[test]
fn a_chord_or_a_menu_command_closes_the_menu_and_goes_on() {
    for case in ["Command-K", "Control-K", "Copy"] {
        let mut w = Window::new(Options {
            probes: Some(false),
            ..Options::default()
        });
        let _rows = w.open();
        w.key(NamedKey::ArrowDown);
        let _ = (heard(), fired(), commands());
        for (key, held) in [
            (NamedKey::Super, Modifiers::SUPER),
            (NamedKey::Control, Modifiers::CONTROL),
        ] {
            w.push(Window::key_input(key, true, held));
            w.push(Window::key_input(key, false, Modifiers::NONE));
        }
        w.push(Window::command(Command::Copy, true));
        w.dispatch();
        w.settle();
        assert!(
            w.is_open(),
            "{case}: a modifier alone, or a repeat, closes nothing"
        );
        assert_eq!(commands(), [Pass::LastStop], "{case}: the repeat went on");
        let chord = |modifiers| Input::Key {
            key: Key::Character('k'),
            code: None,
            pressed: true,
            repeat: false,
            modifiers,
            text: Text::EMPTY,
            command: None,
            stamp: Window::stamp(),
        };
        // A chord's modifier is pressed first, as a host sends it.
        match case {
            "Command-K" => {
                w.push(Window::key_input(NamedKey::Super, true, Modifiers::SUPER));
                w.push(chord(Modifiers::SUPER));
            }
            "Control-K" => {
                w.push(Window::key_input(
                    NamedKey::Control,
                    true,
                    Modifiers::CONTROL,
                ));
                w.push(chord(Modifiers::CONTROL));
            }
            _ => w.push(Window::command(Command::Copy, false)),
        }
        w.dispatch();
        w.settle();
        assert!(!w.is_open(), "{case}: closed");
        assert!(w.picked().is_empty(), "{case}: nothing picked");
        if case == "Copy" {
            assert_eq!(commands(), [Pass::LastStop], "{case}: it went on");
        } else {
            let heard: Vec<_> = heard().into_iter().map(|(pass, c, _)| (pass, c)).collect();
            assert_eq!(heard, [(Pass::LastStop, 'k')], "{case}: it went on");
        }
    }
}

/// F-986: a modifier already held when the menu took the keys (a
/// Control-click's Control, or Command, Shift or Option) makes no chord:
/// with it still held the arrows move and Enter picks. Pressed again (its
/// other key), or let go and then held with a key, a Control or a Command
/// makes one: the menu closes and the key goes on; a Shift or an Option
/// leaves the arrows to the window. A chord whose modifier came with no
/// press of its own (an edge the host never sent) is still one.
#[test]
fn a_modifier_held_from_the_opening_makes_no_chord() {
    for (key, held, chord) in [
        (NamedKey::Control, Modifiers::CONTROL, true),
        (NamedKey::Super, Modifiers::SUPER, true),
        (NamedKey::Shift, Modifiers::SHIFT, false),
        (NamedKey::Alt, Modifiers::ALT, false),
    ] {
        for then in ["Enter", "again", "let go"] {
            let mut w = Window::new(Options::default());
            w.push(Input::Modifiers {
                modifiers: held,
                stamp: Window::stamp(),
            });
            w.dispatch();
            let rows = w.open();
            let at = format!("{key:?}, then {then}");
            w.push(Window::key_input(NamedKey::ArrowDown, true, held));
            w.push(Window::key_input(NamedKey::ArrowDown, false, held));
            w.dispatch();
            w.frame();
            assert!(w.is_open(), "{at}: held from the opening");
            assert_eq!(w.highlight(rows), Some(top_of(0)), "{at}: it moved");
            match then {
                "Enter" => w.push(Window::key_input(NamedKey::Enter, true, held)),
                "again" => w.push(Window::key_input(key, true, held)),
                _ => w.push(Window::key_input(key, false, Modifiers::NONE)),
            }
            if then != "Enter" {
                w.push(Window::key_input(NamedKey::ArrowDown, true, held));
            }
            w.dispatch();
            w.settle();
            if then == "Enter" {
                assert_eq!(w.picked(), [0], "{at}: Enter picks");
                assert!(!w.is_open(), "{at}: picked");
            } else if chord {
                assert!(!w.is_open(), "{at}: a chord");
                assert!(w.picked().is_empty(), "{at}: nothing picked");
            } else {
                assert!(w.is_open(), "{at}: no chord");
                assert_eq!(w.highlight(rows), Some(top_of(0)), "{at}: not moved");
            }
        }
    }
    // The chord's modifier with no press edge: nothing was held at the
    // opening, so it is one.
    let mut w = Window::new(Options::default());
    let _rows = w.open();
    w.push(Window::key_input(
        NamedKey::ArrowDown,
        true,
        Modifiers::CONTROL,
    ));
    w.dispatch();
    w.settle();
    assert!(!w.is_open(), "no edge: still a chord");
}

/// F-1000: a key the menu leaves, made a chord by a Command or a Control
/// held from the opening (a Command-click, then K), closes the menu before
/// it goes on, as any chord does; the window's hotkey node hears it at its
/// last stop. A Shift held from the opening makes no chord: the key goes
/// on and the menu stays open.
#[test]
fn a_chord_made_with_a_modifier_held_from_the_opening_closes_the_menu() {
    for (held, closes) in [
        (Modifiers::SUPER, true),
        (Modifiers::CONTROL, true),
        (Modifiers::SHIFT, false),
    ] {
        let mut w = Window::new(Options {
            probes: Some(false),
            ..Options::default()
        });
        w.push(Input::Modifiers {
            modifiers: held,
            stamp: Window::stamp(),
        });
        w.dispatch();
        let _rows = w.open();
        let _ = (heard(), fired(), commands());
        w.push(Input::Key {
            key: Key::Character('k'),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: held,
            text: Text::EMPTY,
            command: None,
            stamp: Window::stamp(),
        });
        w.dispatch();
        w.settle();
        assert_eq!(!w.is_open(), closes, "{held:?} K");
        assert!(w.picked().is_empty(), "{held:?} K: nothing picked");
        let heard: Vec<_> = heard().into_iter().map(|(pass, c, _)| (pass, c)).collect();
        assert_eq!(heard, [(Pass::LastStop, 'k')], "{held:?} K: it went on");
    }
}

/// F-1000: a Control held from the opening, let go by a release that still
/// carries its flag (as a host may send it), stays held from the opening
/// while the keys carry it: the arrows move. A key without it lets it go;
/// held again with no edge the host sent, it makes a chord.
#[test]
fn a_release_that_keeps_its_flag_and_a_control_held_again_with_no_edge() {
    let mut w = Window::new(Options::default());
    w.push(Input::Modifiers {
        modifiers: Modifiers::CONTROL,
        stamp: Window::stamp(),
    });
    w.dispatch();
    let rows = w.open();
    for (key, pressed) in [
        (NamedKey::ArrowDown, true),
        (NamedKey::Control, false),
        (NamedKey::ArrowDown, true),
    ] {
        w.push(Window::key_input(key, pressed, Modifiers::CONTROL));
    }
    w.dispatch();
    w.frame();
    assert!(
        w.is_open(),
        "its release kept the flag: still held from before"
    );
    assert_eq!(w.highlight(rows), Some(top_of(1)), "both arrows moved");
    w.push(Window::key_input(
        NamedKey::ArrowDown,
        true,
        Modifiers::NONE,
    ));
    w.dispatch();
    w.frame();
    assert_eq!(w.highlight(rows), Some(top_of(2)), "a key without it");
    w.push(Window::key_input(
        NamedKey::ArrowDown,
        true,
        Modifiers::CONTROL,
    ));
    w.dispatch();
    w.settle();
    assert!(!w.is_open(), "held again with no edge: a chord");
    assert!(w.picked().is_empty());
}

/// F-985: one list shared by two windows whose one style differs (13 and
/// 20 points, both its first style) is measured in each: the second
/// window's rows are as wide as its own labels, as with a list of its own,
/// not as the first window's.
#[test]
fn a_list_shared_by_two_windows_is_as_wide_as_each_ones_labels() {
    let width = |lists: [MenuItems<u32>; 2], font_size| {
        let mut w = Window::new(Options {
            lists,
            font_size,
            ..Options::default()
        });
        let rows = w.open();
        w.phases.rect(rows).expect("mounted")[2]
    };
    let shared = items(12);
    let small = width([shared.clone(), shared.clone()], 13.0);
    let large = width([shared.clone(), shared], 20.0);
    let own = width([items(12), items(12)], 20.0);
    assert!(own > small + 1.0, "control: {own} wider than {small}");
    assert_eq!(large, own, "the shared list in the second window");
}

/// A press and a release after a wheel in the same batch pick the row
/// under the pointer after the scroll: the release's place is taken under
/// the offset it was hit-tested with, and read under the new one.
#[test]
fn a_click_after_a_wheel_in_one_batch_picks_the_row_now_under_it() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        ..Options::default()
    });
    let rows = w.open();
    let (port, _) = w.port(rows);
    let at = Point::new(port.x + 40.0, port.y + top_of(2) + 3.0);
    w.move_to(at);
    w.dispatch();
    w.settle();
    assert_eq!(w.highlight(rows), Some(top_of(2)));
    w.push(Window::wheel(top_of(2) - top_of(5)));
    w.push(Window::button(at, true));
    w.push(Window::button(at, false));
    w.dispatch();
    w.settle();
    assert_eq!(
        w.picked(),
        [5],
        "the row under the pointer after the scroll"
    );
}

/// A press on a row, Enter and the release in one batch pick once: Enter
/// picks and closes, and the dismissal cancels the rows' press (they took
/// the pointer at it), so the release picks nothing more.
#[test]
fn a_press_enter_and_release_in_one_batch_pick_once() {
    let mut w = Window::new(Options::default());
    let rows = w.open();
    let (port, _) = w.port(rows);
    let at = Point::new(port.x + 40.0, port.y + top_of(3) + 5.0);
    w.move_to(at);
    w.dispatch();
    w.settle();
    w.push(Window::button(at, true));
    w.push(Window::key_input(NamedKey::Enter, true, Modifiers::NONE));
    w.push(Window::key_input(NamedKey::Enter, false, Modifiers::NONE));
    w.push(Window::button(at, false));
    w.dispatch();
    w.settle();
    assert_eq!(w.picked(), [3], "row 3, once");
    assert!(!w.is_open());
}

/// A release with no press on the rows picks nothing (the press began
/// elsewhere); a press released beside the rows or past the port picks
/// nothing and highlights nothing while there, nor does one the OS took (a
/// cancel), and none leaves a press over; a press and release on a row
/// picks it.
#[test]
fn only_a_press_on_the_rows_released_on_a_row_picks() {
    let mut w = Window::new(Options::default());
    let rows = w.open();
    let (port, port_h) = w.port(rows);
    let at = Point::new(port.x + 40.0, port.y + top_of(3) + 5.0);
    w.move_to(at);
    w.dispatch();
    w.settle();
    w.push(Window::button(at, false));
    w.dispatch();
    w.settle();
    assert!(w.is_open(), "an up with no press");
    assert_eq!(w.highlight(rows), Some(top_of(3)));
    let [_, _, width, _] = w.phases.rect(rows).expect("mounted");
    let beside = Point::new(w.origin(rows).x + width + 20.0, at.y);
    let past = Point::new(at.x, port.y + port_h + 20.0);
    for to in [beside, past] {
        w.push(Window::button(at, true));
        w.move_to(to);
        w.dispatch();
        w.settle();
        assert_eq!(w.highlight(rows), None, "{to:?}: no row under the pointer");
        w.push(Window::button(to, false));
        w.dispatch();
        w.settle();
        assert!(w.is_open(), "{to:?}: released off the rows");
        w.move_to(at);
        w.dispatch();
        w.settle();
    }
    // The releases off the rows came to them: no press is left over.
    w.push(Window::button(at, false));
    w.dispatch();
    w.settle();
    assert!(w.picked().is_empty() && w.is_open(), "no press left over");
    // A press the OS took: its up is swallowed, and a later up finds no
    // press.
    w.push(Window::button(at, true));
    w.push(Input::Cancel {
        stamp: Window::stamp(),
    });
    w.push(Window::button(at, false));
    w.push(Window::button(at, false));
    w.dispatch();
    w.settle();
    assert!(w.picked().is_empty() && w.is_open(), "a cancelled press");
    w.click_at(at);
    w.settle();
    assert_eq!(w.picked(), [3]);
}

/// A wheel under a resting pointer puts it in charge: in a menu the keys
/// opened, the highlight goes from the keys' row to the row under the
/// pointer after the scroll.
#[test]
fn a_wheel_puts_the_resting_pointer_in_charge() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        keys_on: Some(3),
        ..Options::default()
    });
    let rows = w.open();
    let (port, port_h) = w.port(rows);
    w.key(NamedKey::Escape);
    w.settle();
    let rest = Point::new(port.x + 40.0, port.y + port_h / 2.0);
    w.move_to(rest);
    w.dispatch();
    w.settle();
    let rows = w.open();
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(4)), "control: the keys' row");
    w.push(Window::wheel(-3.0 * ITEM_HEIGHT));
    w.dispatch();
    w.settle();
    let offset = w.offset(rows);
    assert!(offset > 0.0, "scrolled: {offset}");
    let y = port_h / 2.0 + offset;
    let top = w.highlight(rows).expect("a row under the pointer");
    assert!(
        top <= y && y < top + ITEM_HEIGHT,
        "the row under the pointer: {top} for {y}"
    );
}

/// Enter on the keys' row scrolled out of the port (a wheel over the bar,
/// which leaves the keys in charge) brings it back and picks nothing; the
/// held key's repeat picks nothing either; the next Enter picks it. A
/// pointer that leaves the rows keeps the keys' row.
#[test]
fn enter_on_a_row_scrolled_away_brings_it_back() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        ..Options::default()
    });
    let rows = w.open();
    let (port, port_h) = w.port(rows);
    w.move_to(Point::new(port.x + 40.0, port.y + top_of(2) + 3.0));
    w.dispatch();
    w.settle();
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(3)), "the keys step on");
    let grip = w.grip(rows);
    w.move_to(grip);
    w.dispatch();
    w.settle();
    assert_eq!(
        w.highlight(rows),
        Some(top_of(3)),
        "a leave keeps the keys' row"
    );
    w.push(Window::wheel(-10.0 * ITEM_HEIGHT));
    w.dispatch();
    w.settle();
    let offset = w.offset(rows);
    assert!(offset > top_of(4), "row 3 out of the port: {offset}");
    assert_eq!(w.highlight(rows), Some(top_of(3)), "still the keys'");
    let enter = |pressed, repeat| Input::Key {
        key: Key::Named(NamedKey::Enter),
        code: None,
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: Window::stamp(),
    };
    w.push(enter(true, false));
    w.dispatch();
    w.settle();
    assert!(
        w.picked().is_empty() && w.is_open(),
        "brought back, not picked"
    );
    let offset = w.offset(rows);
    assert!(
        offset <= top_of(3) && top_of(3) + ITEM_HEIGHT <= offset + port_h,
        "row 3 in the port: {offset}"
    );
    w.push(enter(true, true));
    w.push(enter(false, false));
    w.dispatch();
    w.settle();
    assert!(
        w.picked().is_empty() && w.is_open(),
        "the repeat picks nothing"
    );
    w.key(NamedKey::Enter);
    w.settle();
    assert_eq!(w.picked(), [3]);
}

/// O9, corrected: turning a row off while the menu is open runs the
/// list's lanes that read its props again, and no more than these.
#[test]
fn a_row_turned_off_while_open_runs_the_list_again() {
    let mut w = Window::new(Options::default());
    let rows = w.open();
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(0)));
    let st = w.st;
    w.phases
        .lease()
        .update(st, |page, marks| page.off.edit(marks, |off| *off = 1));
    let visits = w.frame();
    assert_eq!(counts(visits), [2, 2, 1, 2, 1], "[B, M, P, Paint, Props]");
    w.settle();
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(2)), "row 1 passed");
}

/// E2a-7: with a least width wider than the widest label, the rows and the
/// highlight are as wide as the panel.
#[test]
fn the_rows_and_the_highlight_are_as_wide_as_the_panel() {
    let mut w = Window::new(Options {
        least: 320.0,
        ..Options::default()
    });
    let rows = w.open();
    let highlight = w
        .phases
        .nodes()
        .node(rows)
        .and_then(|n| n.prev_sibling())
        .expect("highlight");
    let width = |node| w.phases.rect(node).expect("mounted")[2];
    assert_eq!(width(rows), 320.0);
    assert_eq!(width(highlight), 320.0);
    let mut panel = rows;
    while let Some(up) = w.phases.nodes().node(panel).and_then(|n| n.parent()) {
        if w.phases.rect(up).expect("mounted")[2] > 320.0 + 0.5 {
            break;
        }
        panel = up;
    }
    assert_eq!(width(panel), 320.0, "the panel hugs the list");
}

/// E2a-9: the owner built again with an equal list draws nothing and
/// measures nothing.
#[test]
fn an_equal_list_built_again_draws_nothing() {
    let mut w = Window::new(Options {
        inline: true,
        ..Options::default()
    });
    let _rows = w.open();
    w.settle();
    let st = w.st;
    // The page's view reads `list`: writing it to the same value builds
    // the view again with an equal list.
    w.phases
        .lease()
        .update(st, |page, marks| page.list.edit(marks, |list| *list = 0));
    let again = w.frame();
    let [_, measure, place, paint, _] = counts(again);
    assert_eq!([measure, place, paint], [0, 0, 0], "{again:?}");
}

/// E2a-10: a 40-item menu in a window 200 points high stays inside it and
/// every row is reached by the keys.
#[test]
fn a_long_menu_in_a_low_window_reaches_every_row() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 200,
        ..Options::default()
    });
    let rows = w.open();
    let (port, port_h) = w.port(rows);
    assert!(
        port.y >= 0.0 && port.y + port_h <= 200.0,
        "{port:?} {port_h}"
    );
    for index in 0..40 {
        w.key(NamedKey::ArrowDown);
        w.settle();
        let top = w.highlight(rows).expect("a row highlighted");
        assert!((top - top_of(index)).abs() < 0.5, "row {index}");
        // Drawn inside the port.
        let drawn = w.origin(rows).y + top;
        assert!(
            drawn >= port.y - 0.5 && drawn + ITEM_HEIGHT <= port.y + port_h + 0.5,
            "row {index} at {drawn}, port {} + {port_h}",
            port.y
        );
    }
}

/// E2a-10 by the wheel: in the 40-item menu in a window 200 points high,
/// half-row wheel steps under a pointer resting on the port's last row
/// bring every later row under it, the last one included, and a click
/// there picks it (F-986).
#[test]
fn a_long_menu_in_a_low_window_reaches_every_row_by_wheel() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 200,
        ..Options::default()
    });
    let rows = w.open();
    let (port, port_h) = w.port(rows);
    // Over the last row once the list is at its end, past the end padding.
    let rest = Point::new(port.x + 40.0, port.y + port_h - END_PADDING - 3.0);
    w.move_to(rest);
    w.dispatch();
    w.settle();
    let row_under = |w: &Window| {
        let top = w.highlight(rows)?;
        (0..40).find(|&index| (top_of(index) - top).abs() < 0.5)
    };
    let first = row_under(&w).expect("a row under the pointer");
    let mut seen = vec![first];
    for _ in 0..200 {
        let before = w.offset(rows);
        w.push(Window::wheel(-0.5 * ITEM_HEIGHT));
        w.dispatch();
        w.settle();
        if let Some(row) = row_under(&w)
            && seen.last() != Some(&row)
        {
            seen.push(row);
        }
        if (w.offset(rows) - before).abs() < 0.01 {
            break;
        }
    }
    assert_eq!(
        seen,
        (first..40).collect::<Vec<_>>(),
        "every row from {first}"
    );
    w.click_at(rest);
    w.settle();
    assert_eq!(w.picked(), [39]);
}

/// A wheel sequence that began over the rows still reaches them once the
/// pointer has left the port: it scrolls the list, and the place it gives
/// is out of the port, so no row is highlighted, even where the list goes
/// on above the port's top (F-986).
#[test]
fn a_wheel_that_left_the_port_highlights_no_row() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        ..Options::default()
    });
    let rows = w.open();
    let (port, _) = w.port(rows);
    let at = Point::new(port.x + 40.0, port.y + top_of(2) + 3.0);
    w.move_to(at);
    w.dispatch();
    w.settle();
    w.push(Window::wheel(-(top_of(7) - top_of(2))));
    w.dispatch();
    w.settle();
    let scrolled = w.offset(rows);
    assert!(
        scrolled > top_of(3),
        "rows above the port's top: {scrolled}"
    );
    assert!(
        w.highlight(rows).is_some(),
        "control: the row under the pointer"
    );
    let phased = |phase, dy| Input::Wheel {
        delta: Point::new(0.0, dy),
        phase,
        stamp: Window::stamp(),
    };
    w.push(phased(WheelPhase::Began, 0.0));
    w.dispatch();
    w.move_to(Point::new(at.x, port.y - 10.0));
    w.dispatch();
    w.push(phased(WheelPhase::Changed, -ITEM_HEIGHT));
    w.dispatch();
    w.settle();
    assert!(
        w.offset(rows) > scrolled,
        "the sequence still scrolls the list: {}",
        w.offset(rows)
    );
    assert_eq!(w.highlight(rows), None, "no row is under the pointer");
}

/// A menu opened scrolled ([`MenuList::scrolled`]) with no row for the
/// keys stays where it opened as it takes the focus: the focus's reveal is
/// what the port shows, not the whole list, which would scroll it back to
/// its top. Opened with a row for the keys, the reveal is that row
/// (F-986).
#[test]
fn a_menu_opened_scrolled_stays_there_at_the_focus() {
    let start = top_of(10);
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        scrolled: start,
        ..Options::default()
    });
    let rows = w.open();
    let offset = w.offset(rows);
    assert!((offset - start).abs() < 0.5, "opened at {start}: {offset}");
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        keys_on: Some(30),
        ..Options::default()
    });
    let rows = w.open();
    let (_, port_h) = w.port(rows);
    let offset = w.offset(rows);
    // Row 30 is item 25: five separators come before it.
    let top = top_of(25);
    assert!(
        offset > 0.0 && offset <= top && top + ITEM_HEIGHT <= offset + port_h,
        "row 30 in the port: {offset} + {port_h} for {top}"
    );
}

/// F-1000: a menu opened scrolled while the last input was a key, so that
/// its focus comes as a key's move (which the core reveals), stays where
/// it opened: with no row highlighted, the rows' focus reveals what the
/// port shows, not the whole list from its top.
#[test]
fn a_menu_opened_scrolled_after_a_key_stays_there() {
    let start = top_of(10);
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        scrolled: start,
        ..Options::default()
    });
    // A key that does nothing here: the next focus is a key's move.
    w.key(NamedKey::Escape);
    let rows = w.open();
    let offset = w.offset(rows);
    assert!((offset - start).abs() < 0.5, "opened at {start}: {offset}");
}

/// M4a in a window (design 1.4 §11): a menu of 60 labels shapes each once
/// at its first opening, its Measure and its Paint sharing the shapes, and
/// none when opened again. A second window on the same list shapes them
/// once in its own engine (F-985).
#[test]
fn a_menus_labels_are_shaped_once_in_each_window() {
    let labels: Vec<String> = (0..60).map(|i| format!("Label number {i}")).collect();
    let list = MenuItems::new(
        labels
            .iter()
            .zip(0..)
            .map(|(label, value)| MenuItem::new(label, value)),
    );
    let shapes = |w: &Window| w.phases.text().expect("a text engine").shape_invocations();
    for window in 0..2 {
        let mut w = Window::new(Options {
            lists: [list.clone(), list.clone()],
            ..Options::default()
        });
        let before = shapes(&w);
        let _rows = w.open();
        assert_eq!(shapes(&w) - before, 60, "window {window}: each label once");
        w.key(NamedKey::Escape);
        w.settle();
        assert!(!w.is_open(), "window {window}: closed");
        let before = shapes(&w);
        let _rows = w.open();
        assert_eq!(shapes(&w) - before, 0, "window {window}: opened again");
    }
}

/// A list changed while the menu is open: the keys' row follows its value.
#[test]
fn the_keys_row_follows_its_value_when_the_list_changes() {
    let second = MenuItems::new([
        MenuItem::new("New", 100),
        MenuItem::new("Close", 2),
        MenuItem::new("Open", 0),
    ]);
    let mut w = Window::new(Options {
        lists: [items(4), second],
        ..Options::default()
    });
    let rows = w.open();
    w.key(NamedKey::ArrowDown);
    w.key(NamedKey::ArrowDown);
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(top_of(2)), "Close, value 2");
    let st = w.st;
    w.phases
        .lease()
        .update(st, |page, marks| page.list.edit(marks, |list| *list = 1));
    w.settle();
    let rows = w.phases.focused().expect("the menu keeps the focus");
    assert_eq!(w.highlight(rows), Some(top_of(1)), "value 2 is row 1 now");
    w.key(NamedKey::Enter);
    w.settle();
    assert_eq!(w.picked(), [2]);
}

/// A click on a row picks it; on a disabled row it does nothing.
#[test]
fn a_click_picks_an_enabled_row() {
    let mut w = Window::new(Options {
        enabled: RowMask::ALL.with(1, false),
        ..Options::default()
    });
    let rows = w.open();
    let (port, _) = w.port(rows);
    for (index, picks) in [(1, false), (3, true)] {
        let at = Point::new(port.x + 40.0, port.y + top_of(index) + 5.0);
        w.move_to(at);
        for pressed in [true, false] {
            w.push(if pressed {
                Input::Down {
                    button: Button::Primary,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: Window::stamp(),
                }
            } else {
                Input::Up {
                    button: Button::Primary,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: Window::stamp(),
                }
            });
        }
        w.dispatch();
        w.settle();
        assert_eq!(w.is_open(), !picks, "row {index}");
    }
    assert_eq!(w.picked(), [3]);
}

/// `n` items with no separator: as many rows as items.
fn plain(n: u32) -> MenuItems<u32> {
    MenuItems::new((0..n).map(|i| MenuItem::new(LABELS[i as usize % LABELS.len()], i)))
}

/// M3: a wheel frame under a resting pointer is the port's, the bar's and
/// the highlight's Props, at most three row writes, and no segment.
#[test]
fn a_wheel_frame_is_three_props_and_at_most_three_row_writes() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        ..Options::default()
    });
    let rows = w.open();
    let (port, _) = w.port(rows);
    w.move_to(Point::new(port.x + 40.0, port.y + top_of(2) + 3.0));
    w.dispatch();
    w.settle();
    w.push(Input::Wheel {
        delta: Point::new(0.0, -ITEM_HEIGHT),
        phase: WheelPhase::None,
        stamp: Window::stamp(),
    });
    w.dispatch();
    let step = w.frame();
    assert_eq!(counts(step), [0, 0, 0, 0, 3], "{step:?}");
    let written = w.delta.rows().len();
    assert!((1..=3).contains(&written), "{written} row writes");
    assert!(w.delta.segments().is_empty(), "no segment written");
    w.settle();
    assert_eq!(w.highlight(rows), Some(top_of(3)), "the row now under it");
}

/// E2a-5: a menu opened by a key under a resting pointer keeps the keys'
/// row: the opening's re-test is no move, and a scroll the keys make
/// moves the rows under the pointer without putting it in charge.
#[test]
fn a_key_opened_menu_under_a_resting_pointer_keeps_the_keys_row() {
    let mut w = Window::new(Options {
        lists: [items(40), items(40)],
        height: 300,
        keys_on: Some(3),
        ..Options::default()
    });
    // Where the menu opens: open it once, close it, rest the pointer there.
    let rows = w.open();
    let (port, port_h) = w.port(rows);
    w.key(NamedKey::Escape);
    w.settle();
    assert!(!w.is_open(), "closed by Escape");
    let rest = Point::new(port.x + 40.0, port.y + port_h / 2.0);
    w.move_to(rest);
    w.dispatch();
    w.settle();
    let rows = w.open();
    let (again, _) = w.port(rows);
    assert_eq!(again, port, "the menu opens where it did");
    w.key(NamedKey::ArrowDown);
    assert_eq!(
        w.highlight(rows),
        Some(top_of(4)),
        "the keys' row, not the pointer's"
    );
    w.key(NamedKey::End);
    w.settle();
    assert_eq!(
        w.highlight(rows),
        Some(top_of(39)),
        "the keys scrolled the list under the resting pointer"
    );
    w.key(NamedKey::Enter);
    w.settle();
    assert_eq!(w.picked(), [39]);
}

/// O6: a list that grows to 256 rows while the menu is open draws them
/// (the rows' records reserve follows the list), and the keys reach the
/// last.
#[test]
fn a_list_grown_to_256_rows_while_open_reaches_the_last() {
    let mut w = Window::new(Options {
        lists: [items(12), plain(256)],
        height: 300,
        ..Options::default()
    });
    let _rows = w.open();
    let st = w.st;
    w.phases
        .lease()
        .update(st, |page, marks| page.list.edit(marks, |list| *list = 1));
    w.settle();
    let rows = w.phases.focused().expect("the menu keeps the focus");
    // Down first, with no scroll, so the highlight's row is known.
    w.key(NamedKey::ArrowDown);
    assert_eq!(w.highlight(rows), Some(END_PADDING));
    w.key(NamedKey::End);
    w.settle();
    let last = END_PADDING + 255.0 * ITEM_HEIGHT;
    assert_eq!(w.highlight(rows), Some(last));
    w.key(NamedKey::Enter);
    w.settle();
    assert_eq!(w.picked(), [255]);
}

/// How E2a-8 closes the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Close {
    Pick,
    Escape,
    Outside,
    Tab,
}

/// E2a-8: closing a menu by a pick, by Escape and by a press outside gives
/// the focus back to the node that had it (here its anchor); Tab closes it
/// and steps on from its anchor.
#[test]
fn the_focus_comes_back_after_a_pick_escape_or_a_press_outside_and_tab_steps_on() {
    let mut w = Window::new(Options {
        probes: Some(false),
        ..Options::default()
    });
    let (anchor, after) = (node("anchor"), node("after"));
    for close in [Close::Pick, Close::Escape, Close::Outside, Close::Tab] {
        w.phases.lease().focus(Some(anchor));
        w.settle();
        assert_eq!(
            w.phases.focused(),
            Some(anchor),
            "{close:?}: the anchor first"
        );
        let rows = w.open();
        assert_ne!(rows, anchor);
        match close {
            Close::Pick => {
                w.key(NamedKey::ArrowDown);
                w.key(NamedKey::Enter);
            }
            Close::Escape => {
                w.key(NamedKey::Escape);
            }
            Close::Outside => w.click_at(Point::new(390.0, 590.0)),
            Close::Tab => {
                w.key(NamedKey::Tab);
            }
        }
        w.settle();
        assert!(!w.is_open(), "{close:?}: closed");
        let back = if close == Close::Tab { after } else { anchor };
        assert_eq!(w.phases.focused(), Some(back), "{close:?}");
    }
    assert_eq!(w.picked(), [0], "the pick, and only it, picked");
}

/// Q4 (E2b-2's test, moved into E2a): an app's one-letter shortcut does
/// not fire while a menu is open. The rows take text (`TEXT_ENTRY`), so the
/// window's hotkey node hears the letter at its last stop with the focus
/// taking text, and skips it; the menu stays open. Closed, the same letter
/// fires.
#[test]
fn a_one_letter_shortcut_does_not_fire_while_a_menu_is_open() {
    let mut w = Window::new(Options {
        probes: Some(false),
        ..Options::default()
    });
    let _rows = w.open();
    let _ = (heard(), fired());
    // No label starts with it: typed ahead to nothing, it is still the
    // menu's.
    w.char_key('q', Modifiers::NONE);
    assert_eq!(heard(), []);
    assert!(fired().is_empty(), "no shortcut while the menu is open");
    assert!(w.is_open(), "a letter leaves the menu open");
    w.key(NamedKey::Escape);
    w.settle();
    assert!(!w.is_open());
    w.char_key('q', Modifiers::NONE);
    assert_eq!(heard(), [(Pass::LastStop, 'q', false)]);
    assert_eq!(fired(), ['q'], "closed, the shortcut fires");
}

/// F15, a limit pinned: a hotkey node that preempts
/// (`MountSpec::hotkeys_preempt`) hears a chord before the menu. A chord
/// it handles never reaches the menu, which stays open; one it passes on
/// closes the menu, as any Command chord does.
#[test]
fn a_preempting_hotkey_hears_a_chord_before_the_menu() {
    let mut w = Window::new(Options {
        probes: Some(true),
        ..Options::default()
    });
    let _rows = w.open();
    let _ = (heard(), fired());
    w.char_key('k', Modifiers::SUPER);
    w.settle();
    assert_eq!(heard().first(), Some(&(Pass::Preempt, 'k', true)));
    assert_eq!(fired(), ['k']);
    assert!(
        w.is_open(),
        "the hotkey took Command-K: the menu never heard it"
    );
    w.char_key('j', Modifiers::SUPER);
    w.settle();
    assert_eq!(heard().first(), Some(&(Pass::Preempt, 'j', true)));
    assert!(fired().is_empty());
    assert!(!w.is_open(), "Command-J went on to the menu, which closed");
}

/// The lanes a frame ran and the layout and reconcile work it did: what
/// E2a-1 holds equal between a small page and a large one.
fn work(visits: Visits) -> Vec<u64> {
    let lanes = u8::try_from(LANES).expect("eight lanes");
    let mut out: Vec<u64> = (0..lanes).map(|lane| visits.lane(lane)).collect();
    out.extend([
        visits.memo_runs(),
        visits.layout_hits(),
        visits.placements(),
        visits.compares(),
        visits.skips(),
        visits.check_skips(),
        visits.edge_writes(),
        visits.edges_walked(),
        visits.dry_runs(),
        visits.rounds(),
    ]);
    out
}

/// The Measure and Place runs of every [`Dot`], and its Paint runs.
static DOT_RUNS: AtomicU64 = AtomicU64::new(0);
static DOT_PAINTS: AtomicU64 = AtomicU64::new(0);
/// The Builds of [`BigPage`]'s view, and of [`Opener`]'s.
static PAGE_BUILDS: AtomicU64 = AtomicU64::new(0);
static OPENER_BUILDS: AtomicU64 = AtomicU64::new(0);

/// A page leaf, 8 by 0 points, with a segment of its own: it counts its
/// Measure, Place and Paint runs (it draws nothing).
#[derive(PartialEq)]
struct Dot;

struct DotBody;

impl Body for DotBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        DOT_RUNS.fetch_add(1, Ordering::Relaxed);
        cx.constraints().constrain(Size::new(8.0, 0.0))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, _cx: &mut PlaceCx<'_>) {
        DOT_RUNS.fetch_add(1, Ordering::Relaxed);
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        DOT_PAINTS.fetch_add(1, Ordering::Relaxed);
    }
}

impl Widget for Dot {
    type Body = DotBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> DotBody {
        DotBody
    }
}

/// E2a-1's page: the opener, the one component that reads the menu's
/// flag, above `dots` leaves.
#[derive(PartialEq)]
struct BigPage {
    st: StateId<Page>,
    style: StyleId,
    list: MenuItems<u32>,
    dots: u32,
}

impl Component for BigPage {
    fn view(&self, ui: &mut Ui<'_>) {
        PAGE_BUILDS.fetch_add(1, Ordering::Relaxed);
        ui.column().show(|ui| {
            ui.add(Opener {
                st: self.st,
                style: self.style,
                list: self.list.clone(),
            });
            for key in 0..u64::from(self.dots) {
                ui.add(Dot.key(key));
            }
        });
    }
}

/// The menu's button and the menu: a press or a key on the button opens it.
#[derive(PartialEq)]
struct Opener {
    st: StateId<Page>,
    style: StyleId,
    list: MenuItems<u32>,
}

impl Component for Opener {
    fn view(&self, ui: &mut Ui<'_>) {
        OPENER_BUILDS.fetch_add(1, Ordering::Relaxed);
        let page = ui.state(self.st);
        let menu = *ui.read(&page.menu);
        ui.column().show(|ui| {
            let opens = Action::new(self.st, (), open_menu);
            let Some(anchor) = ui.add(PushButton::new(opens)) else {
                return;
            };
            note("opener", Some(anchor));
            let closed = PopupState::closer(Page::menu(self.st));
            ui.popup(&menu, Popup::menu(Anchor::node(anchor), closed))
                .show(|ui| {
                    ui.popover(Popover::new().padding(EdgeInsets::ZERO))
                        .show(|ui| {
                            let pick = Action::new(self.st, (), pick);
                            ui.add(MenuList::new(&self.list, self.style, pick));
                        });
                });
        });
    }
}

/// `node`'s origin in `phases`' window: its and its ancestors' offsets,
/// and the offsets its ancestors give their children.
fn origin_in(phases: &Phases, node: NodeId) -> Point {
    let mut at = Point::new(0.0, 0.0);
    for (i, hop) in phases.nodes().ancestors(node).enumerate() {
        let [x, y, _, _] = phases.rect(hop).expect("mounted");
        at = Point::new(at.x + x, at.y + y);
        if i > 0 {
            let [dx, dy] = phases.child_offset(hop);
            at = Point::new(at.x + dx, at.y + dy);
        }
    }
    at
}

/// A primary press and release at `at`, the pointer moved there first.
fn click(at: Point) -> [Input; 3] {
    let stamp = Window::stamp();
    [
        Input::Move { at, stamp },
        Input::Down {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        },
        Input::Up {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        },
    ]
}

/// A press and release of `key`.
fn tap(key: NamedKey) -> [Input; 2] {
    [true, false].map(|pressed| Window::key_input(key, pressed, Modifiers::NONE))
}

/// E2a-1's delta: room for a segment per leaf of 10,000.
const BIG_DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 20,
    segments: 16_384,
    runs: 4 * 16_384,
    edits: 1024,
    ids: 16_384,
};

/// E2a-1's window: a [`BigPage`] of `dots` leaves, and each step's work.
struct BigWindow {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    steps: Vec<(&'static str, Vec<u64>)>,
}

impl BigWindow {
    /// The window, settled, with the counters zeroed after the leaves'
    /// first Measure, Place and Paint (counted: the positive control).
    fn new(dots: u32) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(&TextStyle::default().font_size(13.0));
        let cfg = Config {
            text: Some(TextConfig::new(library(), styles)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(400, 600, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                menu: cx.local(PopupState::new()),
                picked: cx.local(Vec::new()),
                list: cx.local(0),
                off: cx.local(0),
                gone: cx.local(false),
            });
            (themes, st)
        };
        let view = BigPage {
            st,
            style,
            list: items(40),
            dots,
        };
        let mut m1 = Self {
            phases: unrooted.root(AppRoot::new(themes, view)),
            delta: FrameDelta::with_capacity(BIG_DELTA),
            pending: Pending::new(),
            st,
            steps: Vec::new(),
        };
        for _ in 0..3 {
            m1.frame();
        }
        assert!(DOT_RUNS.load(Ordering::Relaxed) >= u64::from(2 * dots));
        assert!(
            DOT_PAINTS.load(Ordering::Relaxed) >= 1,
            "the leaves painted"
        );
        for counter in [&DOT_RUNS, &DOT_PAINTS, &PAGE_BUILDS, &OPENER_BUILDS] {
            counter.store(0, Ordering::Relaxed);
        }
        m1
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let now = Instant::now();
        self.phases.rehover(now);
        self.phases.dispatch(&mut self.pending, now);
    }

    /// Dispatch `inputs` and run three frames: the step's work, kept.
    fn step(&mut self, name: &'static str, inputs: &[Input]) {
        let before = self.phases.visits();
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        for _ in 0..3 {
            self.frame();
        }
        let work = work(self.phases.visits().since(before));
        self.steps.push((name, work));
    }

    fn is_open(&mut self) -> bool {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .is_some_and(|page| page.menu.get(&lease).is_open())
    }

    fn picked(&mut self) -> Vec<u32> {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .map(|page| page.picked.get(&lease).clone())
            .unwrap_or_default()
    }

    /// The middle of row `index` of the open menu whose rows are `rows`,
    /// in the window.
    fn row(&self, rows: NodeId, index: u32) -> Point {
        let at = origin_in(&self.phases, rows);
        Point::new(at.x + 40.0, at.y + top_of(index) + 0.5 * ITEM_HEIGHT)
    }
}

/// E2a-1 over a page of `dots` leaves: each step's work, and last the
/// Builds of the opener's component.
fn m1_steps(dots: u32) -> Vec<(&'static str, Vec<u64>)> {
    let mut m1 = BigWindow::new(dots);
    let opener = node("opener");
    let [_, _, w, h] = m1.phases.rect(opener).expect("mounted");
    let button = origin_in(&m1.phases, opener);
    let button = Point::new(button.x + 0.5 * w, button.y + 0.5 * h);
    m1.step("open by press", &click(button));
    assert!(m1.is_open(), "{dots}: opened by a press");
    let rows = m1.phases.focused().expect("the open menu has the focus");
    let hover = m1.row(rows, 3);
    let stamp = Window::stamp();
    m1.step("hover", &[Input::Move { at: hover, stamp }]);
    let wheel = Input::Wheel {
        delta: Point::new(0.0, -3.0 * ITEM_HEIGHT),
        phase: WheelPhase::None,
        stamp,
    };
    m1.step("scroll", &[wheel]);
    let pick_at = m1.row(rows, 7);
    m1.step("pick", &click(pick_at));
    assert!(!m1.is_open(), "{dots}: closed by the pick");
    assert_eq!(m1.picked(), [7], "{dots}: the pick picked row 7");
    m1.phases.lease().focus(Some(opener));
    m1.step("focus the button", &[]);
    m1.step("open by key", &tap(NamedKey::Space));
    assert!(m1.is_open(), "{dots}: opened by Space");
    m1.step("close by Escape", &tap(NamedKey::Escape));
    assert!(!m1.is_open(), "{dots}: closed by Escape");
    let builds = OPENER_BUILDS.load(Ordering::Relaxed);
    m1.steps.push(("opener builds", vec![builds]));
    m1.steps
}

/// E2a-1 (M1): opening a 40-row menu by a press and by a key, hovering,
/// scrolling, picking and closing over a page of 10,000 leaves runs none of
/// the page's leaves (no Measure, Place or Paint) and not its view: only
/// the opener's component builds, once at each open and close, and every
/// step's lanes and layout and reconcile work are the same as over a page
/// of 10.
#[test]
fn a_menu_over_a_page_of_10000_leaves_runs_none_of_them() {
    let small = m1_steps(10);
    let large = m1_steps(10_000);
    assert_eq!(
        DOT_RUNS.load(Ordering::Relaxed),
        0,
        "no leaf measured or placed"
    );
    assert_eq!(DOT_PAINTS.load(Ordering::Relaxed), 0, "no leaf painted");
    assert_eq!(
        PAGE_BUILDS.load(Ordering::Relaxed),
        0,
        "the page's view never built"
    );
    let builds = large.last().expect("steps").1[0];
    assert_eq!(builds, 4, "the opener built at each open and close");
    for (small, large) in small.iter().zip(&large) {
        assert_eq!(small, large, "the same work over 10 and over 10,000 leaves");
    }
}

/// Row `index`'s top in a list with no separators or headings.
fn plain_top(index: u32) -> f32 {
    #[allow(clippy::cast_precision_loss, reason = "small numbers")]
    let rows = index as f32;
    END_PADDING + rows * ITEM_HEIGHT
}

/// E2b-1 (design 1.4 §5.5): letters jump to the first label that starts
/// with them, ignoring case, by the keys' own times: "ne" within 1 s finds
/// "New"; after 1.1 s "e" starts again; the same letter goes on to the
/// next; "new y" takes the space as a letter, and after a pause Space
/// picks.
#[test]
fn letters_typed_ahead_find_a_label_and_a_pause_starts_again() {
    let labels = ["Open", "New", "New Window", "new yard", "Edit", "Exit"];
    let list = MenuItems::new(
        labels
            .into_iter()
            .zip(0..)
            .map(|(l, v)| MenuItem::new(l, v)),
    );
    let mut w = Window::new(Options {
        lists: [list.clone(), list],
        ..Options::default()
    });
    let rows = w.open();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let letter = |c| Key::Character(c);
    w.type_at(letter('n'), "n", at(0));
    assert_eq!(w.highlight(rows), Some(plain_top(1)), "n: New");
    w.type_at(letter('E'), "E", at(900));
    assert_eq!(w.highlight(rows), Some(plain_top(1)), "ne within 1 s: New");
    w.type_at(letter('e'), "e", at(2000));
    assert_eq!(
        w.highlight(rows),
        Some(plain_top(4)),
        "after 1.1 s, e: Edit"
    );
    w.type_at(letter('e'), "e", at(2300));
    assert_eq!(w.highlight(rows), Some(plain_top(5)), "e again: Exit");
    w.type_at(letter('e'), "e", at(2600));
    assert_eq!(w.highlight(rows), Some(plain_top(4)), "round to Edit");
    for (c, ms) in [('n', 5000), ('e', 5100), ('w', 5200)] {
        w.type_at(letter(c), c.encode_utf8(&mut [0; 4]), at(ms));
    }
    w.type_at(Key::Named(NamedKey::Space), " ", at(5300));
    assert!(w.is_open(), "a space while typing picks nothing");
    w.type_at(letter('y'), "y", at(5400));
    assert_eq!(w.highlight(rows), Some(plain_top(3)), "new y: new yard");
    assert!(w.picked().is_empty());
    // A letter that finds nothing starts a word all the same: a space
    // within 1 s of it is a letter, and the keys stay where they were.
    w.type_at(letter('z'), "z", at(6500));
    assert_eq!(w.highlight(rows), Some(plain_top(3)), "z finds nothing");
    w.type_at(Key::Named(NamedKey::Space), " ", at(6900));
    assert!(w.picked().is_empty(), "a space after z is a letter");
    w.type_at(Key::Named(NamedKey::Space), " ", at(8000));
    assert_eq!(w.picked(), [3], "after a pause, Space picks");
}

/// A held letter types once: its repeats are taken and type nothing, so a
/// held "s" stays on the first label with it, and never goes on to the
/// next (two repeats typed would reach "Share").
#[test]
fn a_held_letter_types_once() {
    let labels = ["Open", "Save", "Sort", "Share"];
    let list = MenuItems::new(
        labels
            .into_iter()
            .zip(0..)
            .map(|(l, v)| MenuItem::new(l, v)),
    );
    let mut w = Window::new(Options {
        lists: [list.clone(), list],
        ..Options::default()
    });
    let rows = w.open();
    let start = Instant::now();
    for (pressed, repeat, ms) in [
        (true, false, 0),
        (true, true, 400),
        (true, true, 450),
        (false, false, 500),
    ] {
        let text = if pressed {
            w.pending.text("s")
        } else {
            Text::EMPTY
        };
        w.push(Input::Key {
            key: Key::Character('s'),
            code: None,
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
            text,
            command: None,
            stamp: Stamp::at(start + Duration::from_millis(ms)),
        });
    }
    w.dispatch();
    w.frame();
    assert_eq!(w.highlight(rows), Some(plain_top(1)), "s held: Save");
    assert!(w.picked().is_empty());
}

/// A row with a shortcut widens the list by [`SHORTCUT_GAP`] and the
/// shortcut's text, measured as a label is: three one-row lists, "Open",
/// the shortcut's own text as the label, and "Open" with the shortcut.
#[test]
fn a_shortcut_widens_the_list_by_the_gap_and_its_text() {
    let k = Shortcut::char('k', KeyModifiers::PRIMARY);
    let text = shortcut_text(k, KeyRules::HERE);
    let width = |list: MenuItems<u32>| {
        let mut w = Window::new(Options {
            lists: [list.clone(), list],
            ..Options::default()
        });
        let rows = w.open();
        w.phases.rect(rows).expect("mounted")[2]
    };
    let fixed = INSET + CHECK_COLUMN + TRAIL + INSET;
    let open = width(MenuItems::new([MenuItem::new("Open", 0)]));
    let shortcut = width(MenuItems::new([MenuItem::new(text.as_str(), 0)])) - fixed;
    let both = width(MenuItems::new([MenuItem::new("Open", 0).shortcut(k)]));
    assert!(shortcut > 0.0, "{text}: {shortcut}");
    let expected = open + SHORTCUT_GAP + shortcut;
    assert!(
        (both - expected).abs() < 0.01,
        "{both} wide, not {open} + {SHORTCUT_GAP} + {shortcut}"
    );
}

/// E2b-2: the list takes the keys as text while it has the focus
/// (`TEXT_ENTRY`), so a one-letter shortcut, even a preempting one, does
/// not fire while a letter is typed ahead; the letter moves the highlight.
#[test]
fn a_letter_typed_ahead_fires_no_one_letter_shortcut() {
    let mut w = Window::new(Options {
        probes: Some(true),
        ..Options::default()
    });
    let rows = w.open();
    let _ = (heard(), fired());
    w.char_key('s', Modifiers::NONE);
    assert!(fired().is_empty(), "no shortcut while typing ahead");
    assert_eq!(heard(), [(Pass::Preempt, 's', true)]);
    assert_eq!(w.highlight(rows), Some(top_of(1)), "s: Save as copy");
    assert!(w.is_open());
}

/// Design 1.4 §4.3: a menu button opens on the down of Space, Enter, Up
/// or Down, and keeps that key's repeats and its release: they pick
/// nothing and move no highlight in the menu.
#[test]
fn a_menu_button_opens_on_a_keys_down_and_keeps_the_rest_of_it() {
    for key in [
        NamedKey::Space,
        NamedKey::Enter,
        NamedKey::ArrowUp,
        NamedKey::ArrowDown,
    ] {
        let mut w = Window::new(Options {
            button: true,
            ..Options::default()
        });
        let button = w.focus_menu_button();
        w.push(Window::key_event(key, true, false));
        w.dispatch();
        w.settle();
        assert!(w.popup_up(), "{key:?}'s down opens the menu");
        assert_ne!(w.phases.focused(), Some(button), "the menu has the keys");
        for (pressed, repeat) in [(true, true), (true, true), (false, false)] {
            w.push(Window::key_event(key, pressed, repeat));
        }
        w.dispatch();
        w.settle();
        assert!(w.popup_up(), "{key:?}'s repeats and release leave it open");
        // Enter picks the highlighted row: none, unless a repeat moved it.
        w.key(NamedKey::Enter);
        w.settle();
        assert!(w.picked().is_empty(), "{key:?}: no row was highlighted");
        assert!(w.popup_up());
    }
}

/// E2b-3: a pick runs the button's action once with the row's value, and
/// the menu is closing at the end of that input; a double click on the row
/// picks once; the focus is back on the button.
#[test]
fn a_menu_buttons_pick_runs_its_action_once_then_closes() {
    let mut w = Window::new(Options {
        button: true,
        ..Options::default()
    });
    let button = w.focus_menu_button();
    w.push(Window::key_event(NamedKey::ArrowDown, true, false));
    w.push(Window::key_event(NamedKey::ArrowDown, false, false));
    w.dispatch();
    w.settle();
    let rows = w.phases.focused().expect("the menu has the keys");
    let (port, _) = w.port(rows);
    let row = Point::new(port.x + 40.0, port.y + top_of(2) + 0.5 * ITEM_HEIGHT);
    w.move_to(row);
    for pressed in [true, false, true, false] {
        w.push(Window::button(row, pressed));
    }
    w.dispatch();
    assert_eq!(w.picked(), [2], "picked once, with the row's value");
    assert!(!w.popup_up(), "closing in the same input");
    w.settle();
    assert_eq!(w.picked(), [2]);
    assert_eq!(w.phases.focused(), Some(button), "the focus is back");
}

/// Design 1.4 §4.4: with no items, or none that can be picked, the button
/// draws disabled and opens by no key and no click: no pop-up is mounted,
/// not even one that its list would close at once.
#[test]
fn a_menu_button_with_nothing_to_pick_does_not_open() {
    let none: [MenuItem<u32>; 0] = [];
    for (list, enabled) in [
        (MenuItems::new(none), RowMask::ALL),
        (items(12), RowMask::NONE),
    ] {
        let mut w = Window::new(Options {
            lists: [list.clone(), list],
            enabled,
            button: true,
            ..Options::default()
        });
        let button = w.menu_button();
        w.phases.lease().focus(Some(button));
        w.dispatch();
        w.settle();
        for key in [NamedKey::Space, NamedKey::Enter, NamedKey::ArrowDown] {
            w.key(key);
            assert!(!w.popup_mounted(), "{key:?} opens nothing");
            w.settle();
            assert!(!w.popup_up(), "{key:?} opens nothing");
        }
        let at = w.origin(button);
        w.click_at(Point::new(at.x + 5.0, at.y + 5.0));
        assert!(!w.popup_mounted(), "a click opens nothing");
        w.settle();
        assert!(!w.popup_up(), "a click opens nothing");
    }
}

/// Design 1.4 §4.4: the app disabling the button while its menu is open
/// (its one row that can be picked turned off, the keys on it) closes the
/// menu with no pick, at the dispatch after that frame, with no input (the
/// test's frame runs one, as a window does), and the close asks for its
/// frames; then the focus is nowhere (a disabled button takes none; Tab
/// keeps its place, [`a_menu_button_gone_while_open_keeps_tabs_place`])
/// and the window asks for no frame; enabled again, the button opens
/// nothing by itself.
#[test]
fn a_menu_button_disabled_while_open_closes_with_no_pick() {
    let mut w = Window::new(Options {
        enabled: RowMask::NONE.with(1, true),
        button: true,
        ..Options::default()
    });
    w.focus_menu_button();
    w.key(NamedKey::ArrowDown);
    w.settle();
    assert!(w.popup_up(), "the menu opened");
    w.key(NamedKey::ArrowDown);
    w.settle();
    let st = w.st;
    w.phases
        .lease()
        .update(st, |page, marks| page.off.edit(marks, |off| *off = 1));
    w.frame();
    assert!(!w.popup_up(), "closing at the dispatch after the frame");
    assert!(
        w.phases.wants_frame(),
        "the close asks for the frames that show it"
    );
    w.settle();
    assert!(!w.popup_mounted(), "gone");
    assert_eq!(
        w.phases.focused(),
        None,
        "a disabled button takes no focus back, and no other node gets it"
    );
    assert!(
        !w.phases.wants_frame(),
        "closed, the window asks for no frame"
    );
    assert!(w.picked().is_empty(), "no pick");
    w.phases
        .lease()
        .update(st, |page, marks| page.off.edit(marks, |off| *off = 0));
    w.settle();
    assert!(!w.popup_up(), "enabled again, it opens nothing");
    assert!(w.picked().is_empty());
}

/// A menu button turned off, or taken away, while its menu is open keeps
/// Tab's place (the core's rule for a close with no node to give the
/// focus to): the focus stays nowhere, and Tab goes to the stop after the
/// button, Shift-Tab to the one before it, as if it still held the focus.
#[test]
fn a_menu_button_gone_while_open_keeps_tabs_place() {
    for gone in [false, true] {
        for back in [false, true] {
            let mut w = Window::new(Options {
                enabled: RowMask::NONE.with(1, true),
                button: true,
                flanked: true,
                ..Options::default()
            });
            let button = w.focus_menu_button();
            w.key(NamedKey::ArrowDown);
            w.settle();
            assert!(w.popup_up(), "the menu opened");
            let st = w.st;
            w.phases.lease().update(st, |page, marks| {
                if gone {
                    page.gone.set(marks, true);
                } else {
                    page.off.edit(marks, |off| *off = 1);
                }
            });
            w.frame();
            w.settle();
            assert!(!w.popup_mounted(), "closed, gone {gone}");
            assert_eq!(w.phases.nodes().contains(button), !gone);
            assert_eq!(
                w.phases.focused(),
                None,
                "no control the user did not pick, gone {gone}"
            );
            let modifiers = if back {
                Modifiers::SHIFT
            } else {
                Modifiers::NONE
            };
            w.push(Window::key_input(NamedKey::Tab, true, modifiers));
            w.push(Window::key_input(NamedKey::Tab, false, modifiers));
            w.dispatch();
            w.frame();
            let next = node(if back { "before" } else { "after" });
            assert_eq!(w.phases.focused(), Some(next), "gone {gone}, back {back}");
        }
    }
}

/// Design 1.4 §4.4: a resize closes a menu button's menu, with no pick.
#[test]
fn a_resize_closes_a_menu_buttons_menu() {
    let mut w = Window::new(Options {
        button: true,
        ..Options::default()
    });
    w.focus_menu_button();
    w.key(NamedKey::ArrowDown);
    w.settle();
    assert!(w.popup_up(), "the menu opened");
    w.phases.set_viewport(400, 590, 1.0);
    w.frame();
    assert!(!w.popup_up(), "the resize closes it");
    w.settle();
    assert!(w.picked().is_empty(), "no pick");
}
