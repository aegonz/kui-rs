//! What an action's reducer does through its lease
//! ([`ActionCx::lease`]) stands when the pop-up it was picked in closes: a
//! menu's pick, an alert's button and a popover's dismissal copy a text and
//! give the focus to a field of the page, and the closing pop-up does not
//! take it back to its opener.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{Input, Key, Modifiers, NamedKey, Pending, Stamp, Text};
use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, Body, Config, Lease, MeasureCx, Phases, Rd, StateId, TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::menu::{MenuButton, MenuItem, MenuItems};
use kui_widgets::popup::Anchor;
use kui_widgets::{
    Alert, AppRoot, Component, DialogText, Dismissed, Popover, Popup, PopupState, Ui, Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 128,
};

kui_core::state! {
    struct Page {
        alert: Local<PopupState>,
        popover: Local<PopupState>,
        /// Whether an action gives the focus to the page's field.
        moves: Local<bool>,
    }
}

/// A 40x20 box Tab always stops at, as at a text field: it takes no key.
#[derive(PartialEq)]
struct Field;

struct FieldBody;

impl Body for FieldBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }
}

impl Widget for Field {
    type Body = FieldBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::FOCUSABLE,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> FieldBody {
        FieldBody
    }
}

/// Copies `text`, and gives the focus to `field` when the page says so.
fn copy_and_go(lease: &mut Lease<'_>, st: StateId<Page>, field: NodeId, text: &str) {
    lease.write_clipboard(text);
    let moves = lease.state(st).is_some_and(|page| *page.moves.get(lease));
    if moves {
        lease.focus(Some(field));
    }
}

fn picked(cx: &mut ActionCx<'_>, st: StateId<Page>, field: NodeId, value: u32) {
    copy_and_go(cx.lease(), st, field, &format!("row {value}"));
}

fn confirmed(cx: &mut ActionCx<'_>, st: StateId<Page>, field: NodeId, (): ()) {
    copy_and_go(cx.lease(), st, field, "confirmed");
}

fn answered(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), heard: Dismissed) {
    cx.update(st, |page, marks| {
        page.alert
            .edit(marks, |state| state.dismissed(heard.generation));
    });
}

fn left(cx: &mut ActionCx<'_>, st: StateId<Page>, field: NodeId, heard: Dismissed) {
    cx.update(st, |page, marks| {
        page.popover
            .edit(marks, |state| state.dismissed(heard.generation));
    });
    copy_and_go(cx.lease(), st, field, "left");
}

type Names = Arc<Mutex<HashMap<&'static str, NodeId>>>;

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    style: StyleId,
    items: MenuItems<u32>,
    names: ByPtr<Names>,
}

impl PageView {
    fn named(&self, name: &'static str, node: Option<NodeId>) -> NodeId {
        let node = node.expect("a mount");
        self.names.lock().unwrap().insert(name, node);
        node
    }
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.st);
        let (alert, popover) = (*ui.read(&page.alert), *ui.read(&page.popover));
        let st = self.st;
        ui.column().show(|ui| {
            let field = self.named("field", ui.add(Field));
            let pick = Action::new(st, field, picked);
            let menu = MenuButton::new("Actions", &self.items, self.style, pick);
            let opener = self.named("menu button", ui.add(menu));
            let text = DialogText::new(self.style, self.style);
            let spec = Alert::new("Send?", text, Action::new(st, (), answered))
                .confirm("Send", Action::new(st, field, confirmed))
                .cancel("Cancel");
            ui.alert(&alert, spec);
            let left = Action::new(st, field, left);
            ui.popup(&popover, Popup::popover(Anchor::node(opener), left))
                .show(|ui| {
                    ui.popover(Popover::new()).show(|ui| {
                        self.named("inside", ui.add(Field));
                    });
                });
        });
    }
}

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    names: Names,
}

impl Window {
    /// A window whose actions give the focus to the page's field when
    /// `moves`, the menu button focused, as it opened the pop-up.
    fn new(moves: bool) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let config = Config::default().with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(800, 600, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                alert: cx.local(PopupState::new()),
                popover: cx.local(PopupState::new()),
                moves: cx.local(moves),
            });
            (themes, st)
        };
        let names = Names::default();
        let items = [MenuItem::new("Copy", 0), MenuItem::new("Rename", 1)];
        let view = PageView {
            st,
            style,
            items: MenuItems::new(items),
            names: ByPtr::new(Arc::clone(&names)),
        };
        let mut window = Self {
            phases: unrooted.root(AppRoot::new(themes, view)),
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            st,
            names,
        };
        window.settle();
        let opener = window.opener();
        window.phases.lease().focus(Some(opener));
        window.settle();
        assert_eq!(window.phases.focused(), Some(opener));
        window
    }

    /// Three frames, each with its re-test, as a window runs them.
    fn settle(&mut self) {
        for _ in 0..3 {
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

    /// The menu button's own button, the node under its component: what
    /// each pop-up opens from.
    fn opener(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let children = nodes.children(self.node("menu button")).expect("mounted");
        children.first().expect("its button")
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

    fn open(&mut self, field: fn(&mut Page) -> &mut Local<PopupState>) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| field(page).edit(marks, PopupState::open));
        self.settle();
    }

    /// `key` pressed and let go, then the frames that follow.
    fn key(&mut self, key: NamedKey) {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: Text::EMPTY,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    /// The pop-up open now took the focus from the opener; `answer` closes
    /// it. Then `copied` is on the clipboard, and the field has the focus
    /// when the action moves it, else the opener has it back.
    fn closes(mut self, moves: bool, copied: &str, answer: impl FnOnce(&mut Self)) {
        let (field, opener) = (self.node("field"), self.opener());
        assert!(self.popup_up(), "the pop-up is open");
        let inside = self.phases.focused().expect("the pop-up has the focus");
        assert!(inside != field && inside != opener, "the focus is inside");
        assert!(self.phases.take_clipboard().is_none(), "nothing copied yet");
        answer(&mut self);
        let (_, text) = self.phases.take_clipboard().expect("a copy");
        assert_eq!(&*text, copied);
        let to = if moves { field } else { opener };
        assert_eq!(self.phases.focused(), Some(to), "moves: {moves}");
        assert!(!self.popup_up(), "the pop-up is closed");
    }
}

/// A menu's pick copies its row and moves the focus to the field; one that
/// asks for no focus gives it back to the menu's button (the control).
#[test]
fn a_menus_pick_copies_and_moves_the_focus() {
    for moves in [true, false] {
        let mut window = Window::new(moves);
        window.key(NamedKey::ArrowDown);
        window.closes(moves, "row 1", |window| {
            window.key(NamedKey::End);
            window.key(NamedKey::Enter);
        });
    }
}

/// An alert's button does the same.
#[test]
fn an_alerts_button_copies_and_moves_the_focus() {
    for moves in [true, false] {
        let mut window = Window::new(moves);
        window.open(|page| &mut page.alert);
        window.closes(moves, "confirmed", |window| window.key(NamedKey::Enter));
    }
}

/// So does the action a popover's Escape runs, which the core tells after
/// it asked for the focus to go back.
#[test]
fn a_popovers_dismissal_copies_and_moves_the_focus() {
    for moves in [true, false] {
        let mut window = Window::new(moves);
        window.open(|page| &mut page.popover);
        window.closes(moves, "left", |window| window.key(NamedKey::Escape));
    }
}
