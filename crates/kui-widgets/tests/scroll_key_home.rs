//! A window's main scroll ([`Scroll::main`]): with nothing focused, the keys
//! that scroll move it, as macOS sends keys to a window's main scroll view.
//! A focus takes them first, a key it leaves goes on, and it hears none
//! while hidden. The last main scroll built hears them; when it unmounts,
//! the one built before it hears them again, and the window's takes them
//! back when a sheet closes.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Stamp, Text};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{Body, Config, EventCx, MeasureCx, Phases, PlaceCx, Rd, StateId, lane};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{
    Component, Container, Lay, Popup, PopupState, ScrollAxes, ScrollState, Spacer, Ui, Widget,
    WidgetInput,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 1_024,
    edits: 512,
    ids: 1_024,
};
const DOWN: Key = Key::Named(NamedKey::ArrowDown);
const PAGE_DOWN: Key = Key::Named(NamedKey::PageDown);
const TAB: Key = Key::Named(NamedKey::Tab);

thread_local! {
    /// The nodes a view named, by name, the last naming last.
    static NODES: RefCell<Vec<(&'static str, NodeId)>> = const { RefCell::new(Vec::new()) };
    /// The fresh keys the leaves heard, and which leaf.
    static HEARD: RefCell<Vec<(&'static str, Key)>> = const { RefCell::new(Vec::new()) };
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

/// A 60 x 30 leaf that records the fresh keys it hears and handles none.
#[derive(PartialEq)]
struct Leaf(&'static str, NodeFlags);

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(60.0, 30.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let name = cx.widget::<Leaf>().expect("a leaf").0;
        if let Event::Key {
            key,
            pressed: true,
            repeat: false,
            ..
        } = *event
        {
            HEARD.with_borrow_mut(|heard| heard.push((name, key)));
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

/// A button as Full Keyboard Access sees one: Tab passes it while it is off.
fn button() -> NodeFlags {
    NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::TAB_CONTROL
}

/// A field: Tab always stops on it.
fn field() -> NodeFlags {
    NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::TEXT_ENTRY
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
        /// Whether the first pane is laid out.
        shown: Local<bool>,
        /// Whether the first pane's scroll is main.
        main: Local<bool>,
        /// Whether the second pane, a main scroll too, is mounted.
        second: Local<bool>,
        /// Whether the third pane, not main, is mounted.
        third: Local<bool>,
        /// The sheet, whose content is a main scroll.
        sheet: Local<PopupState>,
    }
}

/// A page of buttons in a scroll 200 x 150 over 1,000, main when `main`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pane {
    name: &'static str,
    state: StateId<ScrollState>,
    main: bool,
}

impl Component for Pane {
    fn view(&self, ui: &mut Ui<'_>) {
        let size = SizedBox::fixed(Size::new(200.0, 150.0));
        let name = self.name;
        ui.sized(size).show(|ui| {
            let scroll = ui.scroll(self.state);
            let scroll = if self.main { scroll.main() } else { scroll };
            note(
                name,
                scroll.show(|ui| {
                    ui.column().show(|ui| {
                        for key in 0..3_u64 {
                            ui.add(Leaf("button", button()).key(key));
                        }
                        ui.add(Spacer::fixed(Size::new(200.0, 1_000.0)));
                    });
                }),
            );
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Ids {
    first: StateId<ScrollState>,
    second: StateId<ScrollState>,
    third: StateId<ScrollState>,
    sheet: StateId<ScrollState>,
    model: StateId<Model>,
}

#[derive(PartialEq)]
struct Screen(Ids);

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let ids = self.0;
        let (shown, main, second, third, sheet) = {
            let model = ui.state(ids.model);
            (
                *ui.read(&model.shown),
                *ui.read(&model.main),
                *ui.read(&model.second),
                *ui.read(&model.third),
                *ui.read(&model.sheet),
            )
        };
        ui.column().show(|ui| {
            ui.add(Leaf("hotkeys", NodeFlags::HOTKEYS));
            note("side", ui.add(Leaf("side", field())));
            ui.container(Hide(!shown)).show(|ui| {
                ui.add(Pane {
                    name: "first",
                    state: ids.first,
                    main,
                });
            });
            if second {
                ui.add(Pane {
                    name: "second",
                    state: ids.second,
                    main: true,
                });
            }
            if third {
                ui.add(Pane {
                    name: "third",
                    state: ids.third,
                    main: false,
                });
            }
            let closer = PopupState::closer(Model::sheet(ids.model));
            ui.popup(&sheet, Popup::sheet(closer)).show(|ui| {
                ui.add(Pane {
                    name: "sheet",
                    state: ids.sheet,
                    main: true,
                });
            });
        });
    }
}

struct Window {
    phases: Phases,
    ids: Ids,
    delta: FrameDelta,
    pending: Pending,
    now: Instant,
}

impl Window {
    fn new() -> Self {
        NODES.with_borrow_mut(Vec::clear);
        let _ = heard();
        let config = Config {
            nodes: 1_024,
            rows: 256,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(400, 800, 1.0);
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let ids = Ids {
            first: lease.insert_state(ScrollState::new),
            second: lease.insert_state(ScrollState::new),
            third: lease.insert_state(ScrollState::new),
            sheet: lease.insert_state(ScrollState::new),
            model: lease.insert_state(|cx| Model {
                shown: cx.local(true),
                main: cx.local(true),
                second: cx.local(false),
                third: cx.local(false),
                sheet: cx.local(PopupState::new()),
            }),
        };
        let phases = unrooted.root(themes.root(Screen(ids)));
        let mut window = Self {
            phases,
            ids,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            now: Instant::now(),
        };
        window.phases.set_full_keyboard_access(false);
        window.send(&[]);
        window
    }

    /// Dispatch `inputs`, then a frame.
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

    /// Let `ms` pass, then dispatch what came due and a frame.
    fn wait(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        self.send(&[]);
    }

    fn key(&self, key: Key, pressed: bool, repeat: bool) -> Input {
        Input::Key {
            key,
            code: None,
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
            text: Text::EMPTY,
            command: None,
            stamp: Stamp::at(self.now),
        }
    }

    fn tap(&mut self, key: Key) {
        let (down, up) = (self.key(key, true, false), self.key(key, false, false));
        self.send(&[down]);
        self.send(&[up]);
    }

    /// The drawn vertical offset of a scroll.
    fn y(&mut self, scroll: StateId<ScrollState>) -> f32 {
        ScrollState::shown_offset(&self.phases.lease(), scroll, ScrollAxes::Both)[1]
    }

    fn model(&mut self, f: impl FnOnce(&mut Model, &mut kui_core::phase::Marks) + 'static) {
        let model = self.ids.model;
        self.phases.lease().update(model, f);
        self.send(&[]);
    }

    fn key_home(&mut self) -> Option<NodeId> {
        self.phases.lease().key_home()
    }
}

/// Full Keyboard Access off, a page of buttons in a main scroll and no
/// focus: Down and Page Down scroll it, a held Down keeps scrolling, a key
/// it does not take (a letter) goes on to the app's last stop, and Tab
/// still moves the focus.
#[test]
fn with_no_focus_the_main_scroll_takes_the_keys_that_scroll() {
    let mut win = Window::new();
    let first = win.ids.first;
    assert_eq!(win.phases.focused(), None);
    assert_eq!(win.key_home(), Some(node("first")), "its frame");
    win.tap(DOWN);
    let down = win.y(first);
    assert!(down > 0.0, "Down scrolled it");
    win.tap(PAGE_DOWN);
    let page = win.y(first);
    assert!(page > down, "Page Down scrolled it on");
    let (press, repeat, up) = (
        win.key(DOWN, true, false),
        win.key(DOWN, true, true),
        win.key(DOWN, false, false),
    );
    win.send(&[press]);
    let pressed = win.y(first);
    win.send(&[repeat]);
    assert!(win.y(first) > pressed, "its repeat scrolled it on");
    assert!(pressed > page);
    win.send(&[up]);
    assert_eq!(heard(), [], "the scroll took them");
    win.tap(Key::Character('a'));
    assert_eq!(heard(), [("hotkeys", Key::Character('a'))]);
    win.tap(TAB);
    assert_eq!(win.phases.focused(), Some(node("side")), "Tab moved it");
}

/// A focus takes the keys first: a field beside the main scroll hears Down,
/// which goes on to the last stop, and the scroll stays.
#[test]
fn a_focus_takes_the_keys_before_the_main_scroll() {
    let mut win = Window::new();
    let first = win.ids.first;
    win.phases.lease().focus(Some(node("side")));
    win.send(&[]);
    assert_eq!(win.phases.focused(), Some(node("side")));
    win.tap(DOWN);
    assert_eq!(heard(), [("side", DOWN), ("hotkeys", DOWN)]);
    assert_eq!(win.y(first), 0.0, "the scroll heard nothing");
}

/// Hidden, the main scroll is not the key home, and a key goes on; shown
/// again, it scrolls. (A hidden frame would take no step either: the key
/// home's own refusal is the kui-core tests'.)
#[test]
fn a_hidden_main_scroll_hears_no_key() {
    let mut win = Window::new();
    let first = win.ids.first;
    win.model(|model, marks| {
        model.shown.set(marks, false);
    });
    assert_eq!(win.key_home(), None);
    win.tap(DOWN);
    assert_eq!(heard(), [("hotkeys", DOWN)]);
    assert_eq!(win.y(first), 0.0);
    win.model(|model, marks| {
        model.shown.set(marks, true);
    });
    win.tap(DOWN);
    assert!(win.y(first) > 0.0, "shown again");
}

/// A sheet whose content is a main scroll: open, its main scroll is the
/// newest key home, but the sheet, with no Tab stop (Full Keyboard Access
/// off), puts the focus on its root, and a focus takes the keys first, so
/// neither scroll moves. Closed and gone, the window's main scroll takes
/// the keys back.
#[test]
fn a_sheets_main_scroll_gives_the_keys_back_when_it_closes() {
    let mut win = Window::new();
    let (first, sheet) = (win.ids.first, win.ids.sheet);
    win.model(|model, marks| {
        model.sheet.edit(marks, PopupState::open);
    });
    win.wait(1_000);
    assert_eq!(win.key_home(), Some(node("sheet")), "the sheet's, newest");
    let focus = win.phases.focused().expect("the sheet took the focus");
    let root = win.phases.nodes().ancestors(node("sheet")).last();
    assert_eq!(Some(focus), root, "its root, with no Tab stop");
    win.tap(DOWN);
    assert_eq!(win.y(sheet), 0.0, "the focus took Down");
    assert_eq!(win.y(first), 0.0, "under the sheet");
    win.model(|model, marks| {
        model.sheet.edit(marks, PopupState::close);
    });
    let mut waits = 0;
    while win.phases.nodes().contains(node("sheet")) {
        assert!(waits < 10, "the sheet closes within ten seconds");
        win.wait(1_000);
        waits += 1;
    }
    assert_eq!(win.key_home(), Some(node("first")), "the window's again");
    assert_eq!(win.phases.focused(), None);
    win.tap(DOWN);
    assert!(win.y(first) > 0.0, "it scrolls");
}

/// Two main scrolls: the second, built last, holds the keys. Its unmount
/// gives them back to the first. A scroll that is not main leaves the key
/// home alone when it builds, and the first stops being the key home only
/// when it stops being main.
#[test]
fn the_last_main_scroll_built_holds_the_keys_and_gives_them_back() {
    let mut win = Window::new();
    let (first, second) = (win.ids.first, win.ids.second);
    win.model(|model, marks| {
        model.second.set(marks, true);
    });
    assert_eq!(win.key_home(), Some(node("second")));
    win.tap(DOWN);
    assert!(win.y(second) > 0.0, "the second scrolled");
    assert_eq!(win.y(first), 0.0, "the first did not");
    win.model(|model, marks| {
        model.second.set(marks, false);
    });
    assert_eq!(win.key_home(), Some(node("first")), "back to the first");
    win.tap(DOWN);
    assert!(win.y(first) > 0.0, "the first scrolled");
    win.model(|model, marks| {
        model.third.set(marks, true);
    });
    assert_eq!(win.key_home(), Some(node("first")), "a scroll not main");
    win.model(|model, marks| {
        model.main.set(marks, false);
    });
    assert_eq!(win.key_home(), None, "it stopped being main");
    let at = win.y(first);
    win.tap(DOWN);
    assert_eq!(win.y(first), at, "no scroll heard it");
    assert_eq!(heard(), [("hotkeys", DOWN)]);
}
