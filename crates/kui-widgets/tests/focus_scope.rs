//! Tab and the arrows among real controls: a `FocusScope` of buttons, a
//! field in one, one inside a scroll, Full Keyboard Access off, a pop-up of
//! buttons alone, the node a pop-up's content names for the focus, a Tab
//! order of a container's own, and a menu that hands its Tab back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Stamp, Step, Text,
};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, Body, Config, EventCx, MeasureCx, Phases, Rd, StateId, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::popup::{Anchor, Reason};
use kui_widgets::{
    AppRoot, Button, Component, Dismissed, FocusScope, Lay, Popup, PopupState, ScrollAxes,
    ScrollState, Spacer, Ui, Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

kui_core::state! {
    struct Page {
        open: Local<PopupState>,
        heard: Local<Option<Reason>>,
        tab: Local<Option<Step>>,
        clicks: Local<u32>,
    }
}

/// A 40x20 box Tab always stops at, as at a text field; one that `types`
/// takes plain keys as one does ([`NodeFlags::TEXT_ENTRY`]).
#[derive(PartialEq)]
struct Field {
    types: bool,
}

struct FieldBody;

impl Body for FieldBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }
}

impl Widget for Field {
    type Body = FieldBody;

    fn spec(&self) -> MountSpec {
        let types = if self.types {
            NodeFlags::TEXT_ENTRY
        } else {
            NodeFlags::NONE
        };
        MountSpec {
            flags: NodeFlags::FOCUSABLE | types,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> FieldBody {
        FieldBody
    }
}

/// A 40x20 box Tab stops at whose Tab closes the pop-up holding it as a
/// pick ([`EventCx::dismiss`] with [`Reason::Chosen`]) and goes on, as a
/// list row that picks on Tab would.
#[derive(PartialEq)]
struct Picker;

struct PickerBody;

impl Body for PickerBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Key {
            key: Key::Named(NamedKey::Tab),
            pressed: true,
            ..
        } = *event
        {
            assert!(cx.dismiss(Reason::Chosen), "its menu is open");
        }
        Handled::No
    }
}

impl Widget for Picker {
    type Body = PickerBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::FOCUSABLE,
            ..MountSpec::new(NodeKind::new(2))
        }
    }

    fn make() -> PickerBody {
        PickerBody
    }
}

/// A key for the node named `name`.
fn id(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

/// The nodes by name, as the page's views name them.
type Names = Arc<Mutex<HashMap<&'static str, NodeId>>>;

/// What the page holds between its first field and its last.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Middle {
    /// Three buttons in a scope.
    Tools(FocusScope),
    /// Two fields, and the Tab order that puts the second first.
    Swapped,
    /// An alert of two buttons, the second named for the focus.
    Alert,
    /// A row of three, the middle one a row of two scopes.
    Nested,
    /// A sheet of three fields, the last in a column of its own, which the
    /// content names for the focus.
    Sheet,
    /// A column scope of a button, a field that types and a button.
    Form,
    /// A column scope of three buttons, 200 x 150, atop 1,000 x 1,000 of
    /// content in a scroll of both axes shown 200 x 200.
    Scrolled,
    /// A field and the menu at it, of a field and a [`Picker`]; `true`
    /// hands its Tab back.
    Menu(bool),
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
    middle: Middle,
    names: ByPtr<Arc<Mutex<HashMap<&'static str, NodeId>>>>,
}

fn clicked(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| {
        page.clicks.edit(marks, |clicks| *clicks += 1);
    });
}

fn dismissed(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), heard: Dismissed) {
    cx.update(st, |page, marks| {
        page.heard.set(marks, Some(heard.reason));
        page.tab.set(marks, heard.tab);
        page.open.edit(marks, |open| {
            open.dismissed(heard.generation);
        });
    });
}

impl PageView {
    fn named(&self, name: &'static str, node: Option<NodeId>) -> Option<NodeId> {
        self.names
            .lock()
            .unwrap()
            .insert(name, node.expect("a mount"));
        node
    }

    fn field(&self, ui: &mut Ui<'_>, name: &'static str) -> Option<NodeId> {
        self.named(name, ui.add(Field { types: false }.key(id(name))))
    }

    fn button(&self, ui: &mut Ui<'_>, name: &'static str) -> Option<NodeId> {
        let button = Button::new(Action::new(self.st, (), clicked));
        self.named(name, ui.add(button.key(id(name))))
    }
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let open = *ui.read(&ui.state(self.st).open);
        let on_dismiss = Action::new(self.st, (), dismissed);
        ui.column().show(|ui| {
            let first = self.field(ui, "first");
            match self.middle {
                Middle::Tools(scope) => {
                    ui.focus_scope(scope).show(|ui| {
                        for name in ["one", "two", "three"] {
                            self.button(ui, name);
                        }
                    });
                }
                Middle::Nested => {
                    ui.focus_scope(FocusScope::row()).show(|ui| {
                        self.button(ui, "one");
                        ui.focus_scope(FocusScope::row()).show(|ui| {
                            self.button(ui, "x");
                            self.button(ui, "y");
                        });
                        self.button(ui, "three");
                    });
                }
                Middle::Swapped => {
                    self.field(ui, "a");
                    let b = self.field(ui, "b");
                    ui.tab_order([first, b]);
                }
                Middle::Alert => {
                    ui.popup(&open, Popup::alert(on_dismiss)).show(|ui| {
                        self.button(ui, "cancel");
                        let ok = self.button(ui, "ok");
                        ui.initial_focus(ok);
                    });
                }
                Middle::Form => {
                    ui.focus_scope(FocusScope::column()).show(|ui| {
                        self.button(ui, "one");
                        self.named("text", ui.add(Field { types: true }.key(id("text"))));
                        self.button(ui, "three");
                    });
                }
                Middle::Scrolled => {
                    ui.sized(SizedBox::fixed(Size::new(200.0, 200.0)))
                        .show(|ui| {
                            ui.scroll(self.scroll).both().show(|ui| {
                                ui.column().show(|ui| {
                                    let tools = SizedBox::fixed(Size::new(200.0, 150.0));
                                    ui.sized(tools).show(|ui| {
                                        ui.focus_scope(FocusScope::column()).show(|ui| {
                                            for name in ["one", "two", "three"] {
                                                self.button(ui, name);
                                            }
                                        });
                                    });
                                    ui.add(Spacer::fixed(Size::new(1_000.0, 1_000.0)));
                                });
                            });
                        });
                }
                Middle::Menu(hands_back) => {
                    let anchor = self.field(ui, "anchor").expect("a mount");
                    let menu = Popup::menu(Anchor::node(anchor), on_dismiss);
                    let menu = if hands_back {
                        menu.tab_hands_back()
                    } else {
                        menu
                    };
                    ui.popup(&open, menu).show(|ui| {
                        self.field(ui, "one");
                        self.named("pick", ui.add(Picker.key(id("pick"))));
                    });
                }
                Middle::Sheet => {
                    ui.popup(&open, Popup::sheet(on_dismiss)).show(|ui| {
                        self.field(ui, "a");
                        self.field(ui, "b");
                        ui.column().show(|ui| {
                            let c = self.field(ui, "c");
                            ui.initial_focus(c);
                        });
                    });
                }
            }
            self.field(ui, "last");
        });
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
    names: Names,
}

impl Window {
    fn new(middle: Middle) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let (themes, st, scroll) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                open: cx.local(PopupState::new()),
                heard: cx.local(None),
                tab: cx.local(None),
                clicks: cx.local(0),
            });
            (themes, st, lease.insert_state(ScrollState::new))
        };
        let names = Names::default();
        let view = PageView {
            st,
            scroll,
            middle,
            names: ByPtr::new(Arc::clone(&names)),
        };
        let mut window = Self {
            phases: unrooted.root(AppRoot::new(themes, view)),
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            st,
            scroll,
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

    /// The name of the focused node, `"?"` for one with none.
    fn focused(&self) -> Option<&'static str> {
        let focus = self.phases.focused()?;
        let names = self.names.lock().unwrap();
        let name = names.iter().find(|(_, node)| **node == focus);
        Some(name.map_or("?", |(name, _)| *name))
    }

    /// The focus after `key`, pressed and let go.
    fn key(&mut self, key: NamedKey) -> Option<&'static str> {
        self.key_with(key, Modifiers::NONE)
    }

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

    fn open(&mut self) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| page.open.edit(marks, PopupState::open));
        self.settle();
    }

    fn clicks(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).unwrap().clicks.get(&lease)
    }

    /// The drawn offset of the page's scroll.
    fn at(&mut self) -> [f32; 2] {
        ScrollState::shown_offset(&self.phases.lease(), self.scroll, ScrollAxes::Both)
    }

    /// The reason the pop-up's owner heard last.
    fn heard(&mut self) -> Option<Reason> {
        let lease = self.phases.lease();
        *lease.state(self.st).unwrap().heard.get(&lease)
    }

    /// The Tab step the pop-up's owner heard last ([`Dismissed::tab`]).
    fn tab(&mut self) -> Option<Step> {
        let lease = self.phases.lease();
        *lease.state(self.st).unwrap().tab.get(&lease)
    }

    fn is_open(&mut self) -> bool {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().open.get(&lease).is_open()
    }

    /// The focus on the node named `name`.
    fn focus(&mut self, name: &str) {
        let node = self.names.lock().unwrap()[name];
        self.phases.lease().focus(Some(node));
        self.settle();
    }
}

/// A row of buttons is one Tab stop: the arrows, Home and End move among
/// them, a button's own key still presses it, the other axis's arrows do
/// nothing, and Tab comes back to the one it left.
#[test]
fn a_row_of_buttons_is_one_tab_stop() {
    use NamedKey::{ArrowDown, ArrowLeft, ArrowRight, End, Home, Space, Tab};
    let mut w = Window::new(Middle::Tools(FocusScope::row().gap(4.0)));
    assert_eq!(w.key(Tab), Some("first"));
    assert_eq!(w.key(Tab), Some("one"));
    assert_eq!(w.key(ArrowRight), Some("two"));
    assert_eq!(w.key(ArrowDown), Some("two"), "not its axis");
    assert_eq!(w.key(Space), Some("two"));
    assert_eq!(w.clicks(), 1);
    assert_eq!(w.key(End), Some("three"));
    assert_eq!(w.key(ArrowRight), Some("three"), "it does not go round");
    assert_eq!(w.key_with(ArrowLeft, Modifiers::SUPER), Some("three"));
    assert_eq!(w.key(ArrowLeft), Some("two"));
    assert_eq!(w.key(Tab), Some("last"));
    assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some("two"));
    assert_eq!(w.key(Home), Some("one"));
    assert_eq!(w.key_with(Tab, Modifiers::SHIFT), Some("first"));
}

/// A column takes the up and down arrows, and one that wraps goes round.
#[test]
fn a_column_wraps_when_told_to() {
    use NamedKey::{ArrowDown, ArrowRight, ArrowUp, Tab};
    let mut w = Window::new(Middle::Tools(FocusScope::column().wrap()));
    w.key(Tab);
    assert_eq!(w.key(Tab), Some("one"));
    assert_eq!(w.key(ArrowUp), Some("three"));
    assert_eq!(w.key(ArrowDown), Some("one"));
    assert_eq!(w.key(ArrowRight), Some("one"), "not its axis");
}

/// Full Keyboard Access off, Tab passes a scope of buttons, one that says
/// they are controls the same way; on, Tab gives either its first.
#[test]
fn without_full_keyboard_access_tab_passes_buttons() {
    for scope in [FocusScope::row(), FocusScope::row().controls()] {
        let mut w = Window::new(Middle::Tools(scope));
        let one = w.names.lock().unwrap()["one"];
        let nodes = w.phases.nodes();
        let bar = nodes.node(one).unwrap().parent().unwrap();
        let marked = nodes.node(bar).unwrap().flags();
        assert_eq!(marked.contains(NodeFlags::TAB_CONTROL), scope.controls);
        w.phases.set_full_keyboard_access(false);
        assert_eq!(w.key(NamedKey::Tab), Some("first"));
        assert_eq!(w.key(NamedKey::Tab), Some("last"), "{scope:?}");
        assert_eq!(w.key(NamedKey::Tab), Some("first"));
        w.phases.set_full_keyboard_access(true);
        assert_eq!(w.key(NamedKey::Tab), Some("one"), "{scope:?}");
    }
}

/// An alert of buttons alone, with Full Keyboard Access off, takes the
/// focus on its own root, the button its content named too: Escape asks its
/// owner, Tab moves nothing, and its close gives the focus back. On, the
/// named button has the focus.
#[test]
fn an_alert_of_buttons_alone_takes_the_focus() {
    let mut w = Window::new(Middle::Alert);
    w.phases.set_full_keyboard_access(false);
    assert_eq!(w.key(NamedKey::Tab), Some("first"));
    w.open();
    let root = w.phases.focused();
    assert_eq!(w.focused(), Some("?"), "none of the page's, nor a button");
    assert_eq!(w.key(NamedKey::Tab), Some("?"));
    assert_eq!(w.phases.focused(), root, "there is no stop to go to");
    assert_eq!(w.key(NamedKey::Escape), Some("first"), "given back");
    assert_eq!(w.heard(), Some(Reason::Cancel));
    w.phases.set_full_keyboard_access(true);
    w.open();
    assert_eq!(w.focused(), Some("ok"));
    assert_eq!(w.key(NamedKey::Tab), Some("cancel"));
    assert_eq!(w.key(NamedKey::Tab), Some("ok"));
}

/// A scope in a scope is one member of it: the arrows go on to the outer
/// scope at the inner one's ends, and come back to where they left it.
#[test]
fn a_scope_in_a_scope_hands_the_arrows_on_at_its_ends() {
    use NamedKey::{ArrowLeft, ArrowRight, Tab};
    let mut w = Window::new(Middle::Nested);
    w.key(Tab);
    assert_eq!(w.key(Tab), Some("one"));
    assert_eq!(w.key(ArrowRight), Some("x"));
    assert_eq!(w.key(ArrowRight), Some("y"));
    assert_eq!(w.key(ArrowRight), Some("three"), "on past the inner end");
    assert_eq!(w.key(ArrowRight), Some("three"), "the outer end stops");
    assert_eq!(w.key(ArrowLeft), Some("y"), "back where it left");
    assert_eq!(w.key(ArrowLeft), Some("x"));
    assert_eq!(w.key(ArrowLeft), Some("one"));
    assert_eq!(w.key(Tab), Some("last"));
}

/// A sheet opens with the focus in the field its content named, however
/// deep; Tab goes on from there.
#[test]
fn a_sheet_opens_at_the_field_its_content_named() {
    let mut w = Window::new(Middle::Sheet);
    w.key(NamedKey::Tab);
    w.open();
    assert_eq!(w.focused(), Some("c"));
    assert_eq!(w.key(NamedKey::Tab), Some("a"));
    assert_eq!(w.key(NamedKey::Tab), Some("b"));
    assert_eq!(w.key(NamedKey::Escape), Some("first"));
}

/// A container's own Tab order puts its nodes first, then the rest.
#[test]
fn a_view_puts_its_fields_in_its_own_order() {
    let mut w = Window::new(Middle::Swapped);
    let lap: Vec<_> = (0..5).filter_map(|_| w.key(NamedKey::Tab)).collect();
    assert_eq!(lap, ["first", "b", "a", "last", "first"]);
}

/// A field in a column scope keeps the up and down arrows, Home and End:
/// the scope takes none of its keys while it has the focus. From it, Tab
/// and Shift-Tab step to the scope's next and previous member, as from a
/// search field in a macOS toolbar, and a button leaves the scope as ever.
/// With Full Keyboard Access off they pass the buttons, so from the field
/// they leave the scope at once.
#[test]
fn a_field_in_a_scope_keeps_its_keys_and_tab_steps_on_from_it() {
    use NamedKey::{ArrowDown, ArrowUp, End, Home, Tab};
    const SHIFT: Modifiers = Modifiers::SHIFT;
    let mut w = Window::new(Middle::Form);
    w.key(Tab);
    assert_eq!(w.key(Tab), Some("one"));
    assert_eq!(w.key(ArrowDown), Some("text"));
    assert_eq!(w.key(ArrowDown), Some("text"), "the field keeps it");
    assert_eq!(w.key(ArrowUp), Some("text"));
    assert_eq!(w.key(End), Some("text"));
    assert_eq!(w.key(Home), Some("text"));
    assert_eq!(w.key(Tab), Some("three"), "the scope's next member");
    assert_eq!(w.key(Tab), Some("last"), "a button leaves the scope");
    assert_eq!(w.key_with(Tab, SHIFT), Some("three"), "back where it left");
    assert_eq!(w.key(ArrowUp), Some("text"));
    assert_eq!(w.key_with(Tab, SHIFT), Some("one"), "its previous member");
    assert_eq!(w.key(Tab), Some("last"), "from a button, Tab leaves");
    assert_eq!(w.key_with(Tab, SHIFT), Some("one"), "back where it left");

    w.phases.set_full_keyboard_access(false);
    assert_eq!(w.key(ArrowDown), Some("text"));
    assert_eq!(
        w.key(Tab),
        Some("last"),
        "no member after it takes the focus"
    );
    assert_eq!(w.key_with(Tab, SHIFT), Some("text"), "back where it left");
    assert_eq!(w.key_with(Tab, SHIFT), Some("first"), "nor one before it");
}

/// A column scope inside a scroll takes the keys it steps with: the up and
/// down arrows, Home and End move the focus and never the scroll, at an end
/// too. The keys it leaves scroll: the arrows across, Page Up and Page Down,
/// Shift-Space, and the arrows with Option or Command; bare Space presses
/// the focused button. Every member shows at the top, so a focus move needs
/// no scroll to show it.
#[test]
fn a_scope_inside_a_scroll_moves_the_focus_not_the_scroll() {
    use NamedKey::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, Home, PageDown, PageUp};
    use NamedKey::{Space, Tab};
    const ALT: Modifiers = Modifiers::ALT;
    const CMD: Modifiers = Modifiers::SUPER;
    const NONE: Modifiers = Modifiers::NONE;
    let mut w = Window::new(Middle::Scrolled);
    w.key(Tab);
    assert_eq!(w.key(Tab), Some("one"));
    let steps = [
        (ArrowDown, "two"),
        (End, "three"),
        (ArrowDown, "three"),
        (ArrowUp, "two"),
        (Home, "one"),
        (ArrowUp, "one"),
    ];
    for (key, to) in steps {
        assert_eq!(w.key(key), Some(to), "{key:?}");
        assert_eq!(w.at(), [0.0, 0.0], "{key:?} moves the focus, not the page");
    }
    // A page of 200 points keeps an eighth, 25, in view; the content is
    // 1,000 x 1,150.
    let scrolls = [
        (ArrowRight, NONE, [40.0, 0.0]),
        (ArrowLeft, NONE, [0.0, 0.0]),
        (PageDown, NONE, [0.0, 175.0]),
        (PageUp, NONE, [0.0, 0.0]),
        (ArrowDown, ALT, [0.0, 175.0]),
        (Space, Modifiers::SHIFT, [0.0, 0.0]),
        (ArrowDown, CMD, [0.0, 950.0]),
        (ArrowRight, CMD, [800.0, 950.0]),
        (ArrowUp, CMD, [800.0, 0.0]),
        (ArrowLeft, CMD, [0.0, 0.0]),
    ];
    for (key, modifiers, to) in scrolls {
        assert_eq!(w.key_with(key, modifiers), Some("one"), "{key:?}");
        assert_eq!(w.at(), to, "{key:?} {modifiers:?}");
    }
    assert_eq!(w.key(Space), Some("one"));
    assert_eq!(w.clicks(), 1, "Space is the button's");
    assert_eq!(w.at(), [0.0, 0.0]);
}

/// A menu's Tab and Shift-Tab close it and step on from its anchor. One told
/// to hand them back (`Popup::tab_hands_back`, design 1.6's test 36) closes
/// with the step in its dismissal and steps nowhere: the focus goes back to
/// its return target (here not its anchor), for its owner to move on. Its
/// other closes hand back no step: Escape, and a Tab its content took to
/// pick, which closed it first.
#[test]
fn tab_hands_back_does_not_step() {
    for hands_back in [false, true] {
        let mut w = Window::new(Middle::Menu(hands_back));
        // Each step's return target is the node the menu's own step does
        // not reach from the anchor.
        let tabs = [
            (Modifiers::NONE, Step::Next, "first", "last"),
            (Modifiers::SHIFT, Step::Back, "last", "first"),
        ];
        for (modifiers, step, from, on) in tabs {
            let say = format!("hands back {hands_back}, {step:?}");
            w.focus(from);
            w.open();
            assert_eq!(w.focused(), Some("one"), "{say}: into the menu");
            let (to, tab) = if hands_back {
                (from, Some(step))
            } else {
                (on, None)
            };
            assert_eq!(w.key_with(NamedKey::Tab, modifiers), Some(to), "{say}");
            assert!(!w.is_open(), "{say}: closed");
            assert_eq!(w.heard(), Some(Reason::Key), "{say}");
            assert_eq!(w.tab(), tab, "{say}");
        }
        w.focus("first");
        w.open();
        assert_eq!(w.key(NamedKey::Escape), Some("first"), "{hands_back}");
        assert_eq!(w.heard(), Some(Reason::Cancel), "{hands_back}");
        assert_eq!(w.tab(), None, "{hands_back}: an Escape hands back no step");
        w.open();
        w.focus("pick");
        let picked = if hands_back { "first" } else { "last" };
        assert_eq!(
            w.key(NamedKey::Tab),
            Some(picked),
            "{hands_back}: a pick's Tab"
        );
        assert!(!w.is_open(), "{hands_back}: picked");
        assert_eq!(w.heard(), Some(Reason::Chosen), "{hands_back}");
        assert_eq!(
            w.tab(),
            None,
            "{hands_back}: a pick's Tab hands back no step"
        );
    }
}
