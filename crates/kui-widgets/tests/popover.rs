//! A popover: its card's width and padding, its focus in and back, the
//! field its content names, and an alert asked from inside it or from the
//! page.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Stamp, Text};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::overlay::Reason;
use kui_core::phase::{
    Action, ActionCx, Body, Config, EventCx, Lens, MeasureCx, Phases, Rd, StateId, lane,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::popup::Anchor;
use kui_widgets::{AppRoot, Button, Component, Lay, Popover, Popup, PopupState, Ui, Widget};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

kui_core::state! {
    struct Page {
        popover: Local<PopupState>,
        inner: Local<PopupState>,
        outer: Local<PopupState>,
        /// How many times the popover's Enter ran ([`Content::Enters`]).
        enters: Local<u32>,
    }
}

/// A 40x20 box Tab always stops at, as at a text field.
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

/// A 40x20 box Tab stops at whose Enter closes the pop-up holding it
/// ([`EventCx::dismiss`]) and goes on: a node that passes the key on.
#[derive(PartialEq)]
struct Closer;

struct CloserBody;

impl Body for CloserBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Key {
            key: Key::Named(NamedKey::Enter),
            pressed: true,
            ..
        } = *event
        {
            assert!(cx.dismiss(Reason::Chosen), "its popover is open");
        }
        Handled::No
    }
}

impl Widget for Closer {
    type Body = CloserBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::FOCUSABLE,
            ..MountSpec::new(NodeKind::new(2))
        }
    }

    fn make() -> CloserBody {
        CloserBody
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

/// What the popover holds.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Content {
    /// Two buttons alone, as a popover of switches has.
    Controls,
    /// A field, then one deep in a column and a row, which the content
    /// names for the focus.
    Deep,
    /// A field, and the alert `inner` declared inside the content.
    Asks,
    /// A field and a [`Closer`], in a popover whose Enter
    /// ([`Popup::on_enter`]) counts.
    Enters,
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    content: Content,
    /// The card's width, if it is told one.
    width: Option<f32>,
    names: ByPtr<Arc<Mutex<HashMap<&'static str, NodeId>>>>,
}

fn pressed(_cx: &mut ActionCx<'_>, _st: StateId<Page>, (): (), (): ()) {}

fn entered(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| page.enters.edit(marks, |n| *n += 1));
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
        self.named(name, ui.add(Field.key(id(name))))
    }

    fn button(&self, ui: &mut Ui<'_>, name: &'static str) -> Option<NodeId> {
        let button = Button::new(Action::new(self.st, (), pressed));
        self.named(name, ui.add(button.key(id(name))))
    }

    /// An alert of one button, open while `state` is.
    fn alert(&self, ui: &mut Ui<'_>, state: PopupState, field: Lens<Page, Local<PopupState>>) {
        ui.popup(&state, Popup::alert(PopupState::closer(field)))
            .show(|ui| {
                self.button(ui, "ok");
            });
    }
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.st);
        let (popover, inner, outer) = (
            *ui.read(&page.popover),
            *ui.read(&page.inner),
            *ui.read(&page.outer),
        );
        ui.column().show(|ui| {
            self.field(ui, "first");
            let Some(anchor) = self.button(ui, "more") else {
                return;
            };
            let closed = PopupState::closer(Page::popover(self.st));
            if self.content == Content::Enters {
                let popup = Popup::popover(Anchor::node(anchor), closed)
                    .on_enter(Action::new(self.st, (), entered), true);
                ui.popup(&popover, popup).show(|ui| {
                    ui.popover(Popover::new()).show(|ui| {
                        self.field(ui, "inside");
                        self.named("closer", ui.add(Closer.key(id("closer"))));
                    });
                });
                self.field(ui, "last");
                return;
            }
            ui.popup(&popover, Popup::popover(Anchor::node(anchor), closed))
                .show(|ui| {
                    let mut card = Popover::new();
                    if let Some(width) = self.width {
                        card = card.width(width);
                    }
                    if self.content == Content::Deep {
                        card = card.padding(EdgeInsets::all(10.3));
                    }
                    let card = ui.popover(card).show(|ui| match self.content {
                        Content::Controls => {
                            ui.column().show(|ui| {
                                self.button(ui, "on");
                                self.button(ui, "off");
                            });
                        }
                        Content::Deep => {
                            // Both hug their fields, so the card with no
                            // width is as wide as a field and its padding.
                            let column = ui.column().hug().show(|ui| {
                                self.field(ui, "near");
                                ui.row().hug().show(|ui| {
                                    let deep = self.field(ui, "deep");
                                    ui.initial_focus(deep);
                                });
                            });
                            self.named("column", column);
                        }
                        Content::Enters => unreachable!("declared above"),
                        Content::Asks => {
                            self.field(ui, "inside");
                            self.alert(ui, inner, Page::inner(self.st));
                        }
                    });
                    self.named("card", card);
                });
            self.alert(ui, outer, Page::outer(self.st));
            self.field(ui, "last");
        });
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    names: Names,
}

impl Window {
    fn new(content: Content) -> Self {
        Self::with(content, Some(200.0), 1.0)
    }

    /// A window at `scale` whose card is `width` wide.
    fn with(content: Content, width: Option<f32>, scale: f32) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(600, 400, scale);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                popover: cx.local(PopupState::new()),
                inner: cx.local(PopupState::new()),
                outer: cx.local(PopupState::new()),
                enters: cx.local(0),
            });
            (themes, st)
        };
        let names = Names::default();
        let view = PageView {
            st,
            content,
            width,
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

    /// The root of the table the node named `name` is in: the pop-up's.
    fn root_of(&self, name: &str) -> Option<NodeId> {
        self.phases.nodes().ancestors(self.node(name)).last()
    }

    /// The card's width, once opened.
    fn card_width(&mut self) -> f32 {
        self.open(|page| &mut page.popover);
        self.phases.rect(self.node("card")).unwrap()[2]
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
        self.focused()
    }

    /// How many times the popover's Enter ran.
    fn enters(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).unwrap().enters.get(&lease)
    }

    /// Open the pop-up whose state `field` reaches.
    fn open(&mut self, field: fn(&mut Page) -> &mut Local<PopupState>) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| field(page).edit(marks, PopupState::open));
        self.settle();
    }

    /// Whether the pop-up whose state `field` reaches is open.
    fn is_open(&mut self, field: fn(&Page) -> &Local<PopupState>) -> bool {
        let lease = self.phases.lease();
        field(lease.state(self.st).unwrap()).get(&lease).is_open()
    }

    fn focus(&mut self, name: &str) {
        let node = self.node(name);
        self.phases.lease().focus(Some(node));
        self.settle();
    }
}

/// The card is as wide as it is told, its content inside its padding and
/// as wide as the card leaves it, and the card as high as its content.
#[test]
fn the_card_is_as_wide_as_told_and_pads_its_content() {
    let mut w = Window::new(Content::Deep);
    w.open(|page| &mut page.popover);
    let [_, _, width, height] = w.phases.rect(w.node("card")).unwrap();
    let [x, y, inner, high] = w.phases.rect(w.node("column")).unwrap();
    assert_eq!((width, x, y, inner), (200.0, 10.0, 10.0, 180.0));
    assert_eq!(high, 40.0, "two fields");
    assert_eq!(height, high + 20.0);
}

/// With no width, the card is as wide as its content; with one wider than
/// the window, or one that is not a number, it is not.
#[test]
fn a_card_with_no_width_takes_its_contents() {
    let fields = 40.0 + 20.0;
    assert_eq!(Window::with(Content::Deep, None, 1.0).card_width(), fields);
    for width in [f32::NAN, f32::INFINITY] {
        let mut w = Window::with(Content::Deep, Some(width), 1.0);
        assert_eq!(w.card_width(), fields, "{width}");
    }
    let wide = Window::with(Content::Deep, Some(10_000.0), 1.0).card_width();
    assert!(wide <= 600.0, "{wide} in a window 600 wide");
}

/// The card's width and padding fall on whole device pixels, rounded to the
/// nearest as a padding's are.
#[test]
fn the_card_rounds_to_device_pixels() {
    let mut w = Window::with(Content::Deep, Some(280.9), 1.5);
    assert_eq!(w.card_width(), 421.0 / 1.5, "421.35 pixels, rounded down");
    let [x, y, ..] = w.phases.rect(w.node("column")).unwrap();
    assert_eq!(
        (x, y),
        (15.0 / 1.5, 15.0 / 1.5),
        "10.3 points, 15.45 pixels"
    );
}

/// A popover of controls alone, Full Keyboard Access off, takes the focus on
/// its root; Escape closes it through its closer, and the focus is back on
/// the page's field. On, its first control has the focus.
#[test]
fn a_popover_of_controls_alone_gives_the_focus_back() {
    let mut w = Window::new(Content::Controls);
    w.phases.set_full_keyboard_access(false);
    w.focus("first");
    w.open(|page| &mut page.popover);
    let root = w.root_of("card");
    assert_eq!(w.phases.focused(), root, "its root, none of the page's");
    assert_eq!(w.key(NamedKey::Escape), Some("first"), "given back");
    assert!(!w.is_open(|page| &page.popover), "closed by its closer");
    w.phases.set_full_keyboard_access(true);
    w.open(|page| &mut page.popover);
    assert_eq!(w.focused(), Some("on"));
    assert_eq!(w.key(NamedKey::Tab), Some("off"));
    assert_eq!(w.key(NamedKey::Escape), Some("first"));
}

/// A popover opens with the focus on the field its content named, however
/// deep.
#[test]
fn a_popover_opens_at_the_field_its_content_named() {
    let mut w = Window::new(Content::Deep);
    w.focus("first");
    w.open(|page| &mut page.popover);
    assert_eq!(w.focused(), Some("deep"));
    assert_eq!(w.key(NamedKey::Tab), Some("near"));
}

/// An alert declared inside the popover's content leaves the popover open
/// under it; one declared on the page closes it.
#[test]
fn an_alert_from_inside_keeps_the_popover_one_from_the_page_closes_it() {
    let mut w = Window::new(Content::Asks);
    w.focus("first");
    w.open(|page| &mut page.popover);
    assert_eq!(w.focused(), Some("inside"));
    w.open(|page| &mut page.inner);
    assert!(w.is_open(|page| &page.popover), "asked from inside");
    assert!(w.is_open(|page| &page.inner));
    assert_eq!(
        w.key(NamedKey::Escape),
        Some("inside"),
        "the alert's cancel"
    );
    assert!(!w.is_open(|page| &page.inner));
    assert!(w.is_open(|page| &page.popover));
    w.open(|page| &mut page.outer);
    assert!(w.is_open(|page| &page.outer));
    assert!(!w.is_open(|page| &page.popover), "asked from the page");
}

/// F-999: a popover's Enter (`Popup::on_enter`) runs while it is open,
/// and not once it closed earlier in the same input: a node in it that
/// closes it on Enter and passes the key on leaves the popover's root, now
/// inert, nothing to run. The control: a field that passes Enter runs it,
/// and the popover stays open.
#[test]
fn a_popover_closed_earlier_in_the_same_input_runs_no_enter() {
    let mut w = Window::new(Content::Enters);
    w.open(|page| &mut page.popover);
    w.focus("inside");
    assert_eq!(w.focused(), Some("inside"));
    w.key(NamedKey::Enter);
    assert_eq!(w.enters(), 1, "control: Enter runs it");
    assert!(
        w.is_open(|page| &page.popover),
        "control: and it stays open"
    );
    w.focus("closer");
    w.key(NamedKey::Enter);
    assert!(!w.is_open(|page| &page.popover), "the closer closed it");
    assert_eq!(w.enters(), 1, "the same Enter runs nothing after it");
}
