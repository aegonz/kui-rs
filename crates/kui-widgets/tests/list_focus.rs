//! The row of a virtual list the key focus is in stays mounted while it is
//! scrolled out of the window: a field in it keeps its focus, its text and
//! its caret, and a pop-up it opened keeps it, or finds it again.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{Input, Key, Modifiers, NamedKey, Pending, Stamp, Text as InputText};
use kui_core::node::NodeId;
use kui_core::phase::{Action, ActionCx, Config, Marks, Phases, StateId, TextConfig};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::edit::Selection;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::list::{Align, List, ListState, PINS};
use kui_widgets::popup::{Anchor, Edge, Reason};
use kui_widgets::{
    Button, Component, Dismissed, FieldState, OwnCx, Popup, PopupState, TextField, TextFieldBody,
    Ui,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 256,
    runs: 1_024,
    edits: 512,
    ids: 1_024,
};
const COUNT: u32 = 1_000;
const PITCH: f32 = 30.0;

thread_local! {
    /// The field each row owns, in the order they were made.
    static FIELDS: RefCell<Vec<(u32, StateId<FieldState>)>> = const { RefCell::new(Vec::new()) };
    /// The menu each row owns, in the order they were made.
    static MENUS: RefCell<Vec<(u32, StateId<Menu>)>> = const { RefCell::new(Vec::new()) };
    /// Each row's button, in the order they were named.
    static BUTTONS: RefCell<Vec<(u32, NodeId)>> = const { RefCell::new(Vec::new()) };
}

/// What `position`'s row made last.
fn last_made<T: Copy>(made: &[(u32, T)], position: u32) -> T {
    let row = made.iter().rev().find(|row| row.0 == position);
    row.expect("the row was mounted").1
}

/// A row with a field: its text and caret are the row's own.
#[derive(PartialEq)]
struct FieldRow(u32, StyleId);

impl Component for FieldRow {
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        let field = cx.state(FieldState::new).expect("room");
        FIELDS.with_borrow_mut(|made| made.push((self.0, field)));
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let field = ui.own::<FieldState>();
        ui.add(TextField::new(field, self.1));
    }
}

kui_core::state! {
    struct Menu {
        open: Local<PopupState>,
        heard: Local<Option<Reason>>,
    }
}

kui_core::state! {
    struct Order {
        moved: Local<u32>,
    }
}

fn dismissed(cx: &mut ActionCx<'_>, menu: StateId<Menu>, (): (), heard: Dismissed) {
    cx.update(menu, |menu, marks| {
        menu.heard.set(marks, Some(heard.reason));
        menu.open.edit(marks, |open| {
            open.dismissed(heard.generation);
        });
    });
}

const fn nothing(_: &mut Menu, _: &mut Marks) {}

/// A row with a button and the pop-up it opens, at the button or, with
/// `at_window`, at the window's middle.
#[derive(PartialEq)]
struct MenuRow {
    position: u32,
    style: StyleId,
    at_window: bool,
}

impl Component for MenuRow {
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        let menu = cx
            .state(|cx| Menu {
                open: cx.local(PopupState::new()),
                heard: cx.local(None),
            })
            .expect("room");
        MENUS.with_borrow_mut(|made| made.push((self.position, menu)));
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let menu = ui.own::<Menu>();
        let open = *ui.read(&ui.state(menu).open);
        let act = Action::on(menu, nothing);
        let Some(button) = ui.add(Button::labeled("Open", self.style, act)) else {
            return;
        };
        BUTTONS.with_borrow_mut(|made| made.push((self.position, button)));
        let on_dismiss = Action::new(menu, (), dismissed);
        let popup = if self.at_window {
            Popup::popover(Anchor::Window(Edge::Center), on_dismiss)
        } else {
            Popup::menu(Anchor::node(button), on_dismiss)
        };
        let style = self.style;
        ui.popup(&open, popup).show(|ui| {
            ui.add(Button::labeled("Pick", style, act));
        });
    }
}

/// What the list's rows show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    /// A field.
    Field,
    /// A button whose menu opens at it.
    Menu,
    /// A button whose popover opens at the window's middle.
    Popover,
}

/// The rows' arg: what they show, and how far the items moved up.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Arg {
    show: Show,
    style: StyleId,
    moved: u32,
}

/// The row at `position` is item `position + moved`.
fn item(position: u32, arg: Arg) -> u64 {
    u64::from(position) + u64::from(arg.moved)
}

fn row(ui: &mut Ui<'_>, position: u32, arg: Arg) {
    let Arg { show, style, moved } = arg;
    match show {
        Show::Field => {
            ui.add(FieldRow(position + moved, style));
        }
        Show::Menu | Show::Popover => {
            ui.add(MenuRow {
                position,
                style,
                at_window: show == Show::Popover,
            });
        }
    }
}

/// The list, then a button outside it.
#[derive(PartialEq)]
struct Screen {
    list: StateId<ListState>,
    outside: StateId<Menu>,
    order: StateId<Order>,
    show: Show,
    style: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().show(|ui| {
            let arg = Arg {
                show: self.show,
                style: self.style,
                moved: *ui.read(&ui.state(self.order).moved),
            };
            let rows = ui.list(List::of(self.list)).row(row, arg).keys(item);
            rows.flex(1).show();
            let act = Action::on(self.outside, nothing);
            if let Some(button) = ui.add(Button::labeled("Outside", self.style, act)) {
                BUTTONS.with_borrow_mut(|made| made.push((COUNT, button)));
            }
        });
    }
}

struct Window {
    phases: Phases,
    list: StateId<ListState>,
    order: StateId<Order>,
    delta: FrameDelta,
    pending: Pending,
}

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

impl Window {
    fn new(show: Show) -> Self {
        FIELDS.with_borrow_mut(Vec::clear);
        MENUS.with_borrow_mut(Vec::clear);
        BUTTONS.with_borrow_mut(Vec::clear);
        let mut declared = DeclaredStyles::new();
        let text = TextStyle::default().font_size(14.0).max_lines(1);
        let style = declared.declare(&text.overflow(TextOverflow::Visible));
        let config = Config {
            nodes: 2_048,
            rows: 512,
            ..Config::default()
        };
        let config = config.with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(400, 300, 1.0);
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let list = lease.insert_state(|cx| ListState::new(cx, COUNT, PITCH, 0.0));
        let outside = lease.insert_state(|cx| Menu {
            open: cx.local(PopupState::new()),
            heard: cx.local(None),
        });
        let order = lease.insert_state(|cx| Order { moved: cx.local(0) });
        let screen = Screen {
            list,
            outside,
            order,
            show,
            style,
        };
        let phases = unrooted.root(themes.root(screen));
        let mut window = Self {
            phases,
            list,
            order,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
        };
        window.settle();
        window
    }

    fn frame(&mut self) {
        self.delta.reset();
        let frame = self.phases.frame(false, &mut self.delta);
        assert_eq!(frame.deferred, 0, "no phase write is deferred");
        self.phases.rehover(Instant::now());
    }

    /// Dispatch `inputs`, then frames and dispatches until nothing is owed.
    fn input(&mut self, inputs: &[Input]) {
        for &input in inputs {
            self.pending.push(input);
        }
        self.settle();
    }

    fn settle(&mut self) {
        for _ in 0..16 {
            self.phases.dispatch(&mut self.pending, Instant::now());
            self.frame();
            if !self.phases.wants_frame() {
                return;
            }
        }
        panic!("the window never settles");
    }

    fn list(&mut self, f: impl FnOnce(&mut ListState, &mut Marks)) {
        let list = self.list;
        self.phases.lease().update(list, f);
        self.settle();
    }

    fn scroll_to(&mut self, position: u32) {
        self.list(|list, marks| list.scroll_to(marks, position, Align::Top));
    }

    /// Whether the list's window (its pins aside) holds `position`.
    fn in_window(&mut self, position: u32) -> bool {
        let list = self.list;
        let lease = self.phases.lease();
        let state = lease.state(list).expect("the list");
        state.window(&lease).contains(&position)
    }

    fn focus(&mut self, to: Option<NodeId>) {
        self.phases.lease().focus(to);
        self.settle();
    }

    fn mounted(&self, node: NodeId) -> bool {
        self.phases.nodes().contains(node)
    }

    /// Every field mounted, in tree order.
    fn fields(&self) -> Vec<NodeId> {
        self.nodes_with(|phases, node| {
            let field = phases.body::<TextFieldBody<StateId<FieldState>>>(node);
            field.is_some()
        })
    }

    fn nodes_with(&self, is: impl Fn(&Phases, NodeId) -> bool) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if is(&self.phases, node) {
                out.push(node);
            }
            let kids = self.phases.nodes().children(node).expect("mounted");
            let kids: Vec<NodeId> = kids.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    /// A field's text and selection, as the row at `position` made it last.
    fn field(&mut self, position: u32) -> (String, Selection) {
        let field = FIELDS.with_borrow(|made| last_made(made, position));
        let lease = self.phases.lease();
        let state = lease.state(field).expect("the row's field");
        let value = state.get(&lease);
        (value.text().to_owned(), value.selection())
    }

    fn key(&mut self, named: NamedKey) {
        self.key_with(named, Modifiers::NONE);
    }

    fn key_with(&mut self, named: NamedKey, modifiers: Modifiers) {
        let key = |pressed| Input::Key {
            key: Key::Named(named),
            code: None,
            pressed,
            repeat: false,
            modifiers,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(Instant::now()),
        };
        self.input(&[key(true), key(false)]);
    }

    fn type_char(&mut self, ch: char) {
        let text = self.pending.text(ch.encode_utf8(&mut [0; 4]));
        let stamp = Stamp::at(Instant::now());
        self.input(&[Input::Key {
            key: Key::Character(ch),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text,
            command: None,
            stamp,
        }]);
    }

    /// Open the row's pop-up with the focus on its button, as a press of
    /// the button does.
    fn open_menu(&mut self, position: u32) -> NodeId {
        let button = button(position);
        self.focus(Some(button));
        assert_eq!(self.phases.focused(), Some(button));
        let menu = menu(position);
        self.phases.lease().update(menu, |menu: &mut Menu, marks| {
            menu.open.edit(marks, PopupState::open);
        });
        self.settle();
        let focus = self.phases.focused().expect("the pop-up took the focus");
        assert_ne!(focus, button, "the focus went into the pop-up");
        button
    }

    /// Whether the row's pop-up is open, and why it closed last.
    fn menu(&mut self, position: u32) -> (bool, Option<Reason>) {
        let menu = menu(position);
        let lease = self.phases.lease();
        let state = lease.state(menu).expect("the row's menu");
        (state.open.get(&lease).is_open(), *state.heard.get(&lease))
    }
}

/// `position`'s button (the one outside the list at [`COUNT`]).
fn button(position: u32) -> NodeId {
    BUTTONS.with_borrow(|made| last_made(made, position))
}

fn menu(position: u32) -> StateId<Menu> {
    MENUS.with_borrow(|made| last_made(made, position))
}

/// A focused field with a caret inside its text keeps its node, its focus,
/// its text and its caret through a scroll away and back, and takes what is
/// typed while it is out of view. The focus leaving it lets its row go.
#[test]
fn focused_row_pinned() {
    let mut win = Window::new(Show::Field);
    let node = win.fields()[2];
    win.focus(Some(node));
    for ch in "abcd".chars() {
        win.type_char(ch);
    }
    win.key(NamedKey::ArrowLeft);
    win.key(NamedKey::ArrowLeft);
    let (text, caret) = win.field(2);
    assert_eq!(text, "abcd");
    assert!(caret.is_caret() && caret.head == 2, "{caret:?}");

    for away in [600, COUNT - 1, 40] {
        win.scroll_to(away);
        assert!(!win.in_window(2), "row 2 is out of the window at {away}");
        assert!(win.mounted(node), "its row stays mounted at {away}");
        assert_eq!(win.phases.focused(), Some(node));
        assert_eq!(win.field(2), (text.clone(), caret));
    }
    win.type_char('x');
    win.scroll_to(0);
    assert!(win.in_window(2));
    assert_eq!(win.fields()[2], node, "back in its place, the same node");
    assert_eq!(win.phases.focused(), Some(node));
    let (text, caret) = win.field(2);
    assert_eq!((text.as_str(), caret.head), ("abxcd", 3));
    let made = FIELDS.with_borrow(|made| made.iter().filter(|row| row.0 == 2).count());
    assert_eq!(made, 1, "the row was never made again");

    // Out of the window, then the focus leaves the row: it goes.
    win.scroll_to(600);
    assert!(win.mounted(node));
    win.focus(Some(button(COUNT)));
    assert!(!win.mounted(node), "let go with the focus");
    let window = win.fields().len();
    // A focus that moves to a row in the window keeps no other row.
    let shown = win.fields()[3];
    win.focus(Some(shown));
    assert_eq!(win.fields().len(), window);
}

/// The focused row counts on top of the pins asked for, and a row both
/// pinned and focused is named once.
#[test]
fn a_focused_row_takes_no_pin() {
    let mut win = Window::new(Show::Field);
    let rows = win.fields();
    win.list(|list, marks| {
        for p in 0..PINS as u32 {
            assert!(list.pin(marks, u64::from(p), p));
        }
    });
    win.scroll_to(600);
    let pinned = win.fields().len();
    assert!(rows[..PINS].iter().all(|&row| win.mounted(row)));
    assert!(!win.mounted(rows[PINS]));

    win.scroll_to(0);
    let focused = win.fields()[PINS + 1];
    win.focus(Some(focused));
    win.scroll_to(600);
    assert!(rows[..PINS].iter().all(|&row| win.mounted(row)));
    assert!(win.mounted(focused));
    assert_eq!(win.fields().len(), pinned + 1);

    win.focus(Some(rows[1]));
    assert!(!win.mounted(focused));
    assert_eq!(win.fields().len(), pinned, "pinned and focused, named once");
}

/// Tab from a focused row above the window goes to the window's first row,
/// and Shift-Tab from one below it to the window's last: kept rows are named
/// in the order of their positions.
#[test]
fn tab_goes_on_from_a_focused_row_out_of_the_window() {
    let mut win = Window::new(Show::Field);
    let node = win.fields()[2];
    win.focus(Some(node));
    win.scroll_to(600);
    let fields = win.fields();
    assert_eq!(fields[0], node, "before the window's rows");
    win.key(NamedKey::Tab);
    assert_eq!(win.phases.focused(), Some(fields[1]));
    assert!(!win.mounted(node));

    // A row past the window is named after it.
    let node = fields[5];
    win.focus(Some(node));
    win.scroll_to(0);
    let fields = win.fields();
    assert_eq!(fields.last(), Some(&node));
    win.key_with(NamedKey::Tab, Modifiers::SHIFT);
    assert_eq!(win.phases.focused(), Some(fields[fields.len() - 2]));
    assert!(!win.mounted(node));
}

/// The focus moves to a row in the same frame as a jump takes that row out of
/// the window: the new row is kept, and the one that had the focus is not.
#[test]
fn a_focus_that_moves_with_a_jump_keeps_the_new_row() {
    let mut win = Window::new(Show::Field);
    let fields = win.fields();
    win.focus(Some(fields[1]));
    let list = win.list;
    let mut lease = win.phases.lease();
    lease.focus(Some(fields[3]));
    lease.update(list, |list, marks| {
        list.scroll_to(marks, 600, Align::Top);
    });
    win.settle();
    assert!(!win.in_window(3));
    assert_eq!(win.phases.focused(), Some(fields[3]));
    assert!(win.mounted(fields[3]));
    assert!(!win.mounted(fields[1]));
}

/// The rows move under the focused one. In the window its row follows its
/// item. Out of the window it goes with its key, unless the key is pinned at
/// its new position.
#[test]
fn a_focused_rows_key_follows_its_item_or_goes() {
    let move_up = |win: &mut Window, by: u32| {
        let order = win.order;
        win.phases.lease().update(order, move |order, marks| {
            order.moved.set(marks, by);
        });
        win.settle();
    };
    let mut win = Window::new(Show::Field);
    let node = win.fields()[5];
    win.focus(Some(node));
    move_up(&mut win, 2);
    assert_eq!(win.fields()[3], node, "item 5 is at position 3");
    assert_eq!(win.phases.focused(), Some(node));

    win.scroll_to(600);
    assert!(win.mounted(node));
    let (list, order) = (win.list, win.order);
    let mut lease = win.phases.lease();
    lease.update(order, |order, marks| {
        order.moved.set(marks, 4);
    });
    lease.update(list, |list, marks| {
        assert!(list.pin(marks, 5, 1));
    });
    win.settle();
    assert_eq!(win.phases.focused(), Some(node), "pinned at its new place");

    move_up(&mut win, 3);
    assert!(!win.mounted(node), "its key moved and its pin did not");
    assert_ne!(win.phases.focused(), Some(node));
}

/// The rows end before the focused row, or move so that its key is out of
/// the window: the row goes, and the focus with it.
#[test]
fn a_focused_row_past_the_rows_goes() {
    let mut win = Window::new(Show::Field);
    win.scroll_to(900);
    let node = win.fields()[3];
    win.focus(Some(node));
    win.scroll_to(0);
    assert!(win.mounted(node));
    win.list(|list, marks| list.set_count(marks, 100));
    assert!(!win.mounted(node), "no row holds it");
    assert_ne!(win.phases.focused(), Some(node));
}

/// A menu anchored to its row's button holds the focus when the row scrolls
/// out of the window. Its anchor is clipped away, so it closes, and the
/// focus goes back to the button, in the row that stayed mounted.
#[test]
fn a_menu_whose_row_scrolls_away_gives_the_focus_back_to_the_row() {
    let mut win = Window::new(Show::Menu);
    let button = win.open_menu(2);
    assert_eq!(win.menu(2), (true, None));
    win.scroll_to(600);
    assert!(!win.in_window(2));
    assert!(win.mounted(button), "the row stays mounted");
    assert_eq!(win.menu(2), (false, Some(Reason::AnchorGone)));
    assert_eq!(win.phases.focused(), Some(button), "the focus came back");
    win.scroll_to(0);
    assert_eq!(win.phases.focused(), Some(button));
    win.focus(None);
    win.scroll_to(600);
    assert!(!win.mounted(button), "let go with the focus");
}

/// A popover at the window's middle outlives its row's scroll: it holds the
/// focus, so the row that declared it stays mounted, and it stays open. Its
/// close gives the focus back to the row.
#[test]
fn a_window_popover_keeps_its_row() {
    let mut win = Window::new(Show::Popover);
    let outside = button(COUNT);
    let button = win.open_menu(2);
    let inside = win.phases.focused();
    win.scroll_to(600);
    assert!(!win.in_window(2));
    assert!(
        win.mounted(button),
        "the row that declared it stays mounted"
    );
    assert_eq!(win.menu(2), (true, None), "still open");
    assert_eq!(win.phases.focused(), inside);
    win.key(NamedKey::Escape);
    assert_eq!(win.menu(2), (false, Some(Reason::Cancel)));
    assert_eq!(win.phases.focused(), Some(button));
    assert!(win.mounted(button), "the focus is in the row again");
    win.focus(Some(outside));
    assert!(!win.mounted(button), "let go with the focus");
}
