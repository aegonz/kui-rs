//! Sheets and alerts: the order Enter takes (the focused control, then the
//! default button), Escape and Cancel asking, a destructive alert's Enter
//! doing nothing, held keys, a disabled default, an alert answered once
//! however fast the answers come, the focus given back after two alerts
//! with only buttons, and the app's undo out of reach under an alert.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Button as Pointer, Command, Event, Handled, Input, Key, Modifiers, NamedKey, Pass, Pending,
    Point, Stamp, Text,
};
use kui_core::layout::Size;
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::overlay::Reason;
use kui_core::phase::{
    Action, ActionCx, Body, Config, EventCx, Lease, MeasureCx, Phases, Rd, StateId, TextConfig,
    lane,
};
use kui_core::slots::At;
use kui_core::undo::{Outcome, UndoEdit};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, TextStyle};
use kui_types::MenuText;
use kui_widgets::{
    Alert, AppRoot, Button, Component, DialogText, Dismissed, Lay, PopupState, Sheet, Ui, Widget,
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
        sheet: Local<PopupState>,
        alert: Local<PopupState>,
        inner: Local<PopupState>,
        /// The default's runs.
        confirms: Local<u32>,
        /// The content button's presses.
        presses: Local<u32>,
        /// The other button's runs.
        others: Local<u32>,
        /// The sheet's dismissals heard, the last reason.
        asks: Local<u32>,
        reason: Local<Option<Reason>>,
        /// The alert's dismissals heard.
        dismissals: Local<u32>,
        /// The app edit's undos.
        undos: Local<u32>,
    }
}

kui_core::state! {
    /// Another state than the dismissal's: what an alert's delete writes.
    struct Drafts {
        deleted: Local<Option<u64>>,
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

/// The window's hotkey node: it counts the Enter presses that reach the
/// last stop, the ones no pop-up and no control took.
struct EnterCount(Arc<AtomicU32>);

impl Body for EnterCount {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Key {
            key: Key::Named(NamedKey::Enter),
            pressed: true,
            ..
        } = *event
            && cx.pass() == Pass::LastStop
        {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        Handled::No
    }
}

/// A root of its own for the hotkey node.
struct BareRoot;

impl Body for BareRoot {}

fn id(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

type Names = Arc<Mutex<HashMap<&'static str, NodeId>>>;

fn confirm(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| page.confirms.edit(marks, |n| *n += 1));
}

fn press(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| page.presses.edit(marks, |n| *n += 1));
}

fn other(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), (): ()) {
    cx.update(st, |page, marks| page.others.edit(marks, |n| *n += 1));
}

/// The app's edit behind the alert: its undo counts.
struct Edit(StateId<Page>);

impl UndoEdit for Edit {
    fn name(&self) -> MenuText {
        MenuText::new("Edit")
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        cx.update(self.0, |page, marks| page.undos.edit(marks, |n| *n += 1))
            .map_or(Outcome::Gone, |()| Outcome::Done)
    }

    fn redo(&mut self, _cx: &mut Lease<'_>) -> Outcome {
        Outcome::Done
    }
}

/// A sheet's dismissal that only counts: the sheet stays open.
fn ask(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), dismissed: Dismissed) {
    cx.update(st, |page, marks| {
        page.asks.edit(marks, |n| *n += 1);
        page.reason.edit(marks, |r| *r = Some(dismissed.reason));
    });
}

/// An alert's dismissal: noted, then its state closed for that opening.
fn closed(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), dismissed: Dismissed) {
    cx.update(st, |page, marks| {
        page.reason.edit(marks, |r| *r = Some(dismissed.reason));
        page.dismissals.edit(marks, |n| *n += 1);
        page.alert.edit(marks, |state| {
            state.dismissed(dismissed.generation);
        });
    });
}

fn inner_closed(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), dismissed: Dismissed) {
    cx.update(st, |page, marks| {
        page.inner.edit(marks, |state| {
            state.dismissed(dismissed.generation);
        });
    });
}

fn delete(cx: &mut ActionCx<'_>, st: StateId<Drafts>, draft: u64, (): ()) {
    cx.update(st, |drafts, marks| {
        drafts.deleted.edit(marks, |d| *d = Some(draft))
    });
}

/// What the window shows over its page.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shows {
    /// A sheet of a field and a button, a confirm (`enabled`) and a Cancel.
    Sheet { enabled: bool },
    /// The same sheet with a Cancel alone: no default.
    NoDefault,
    /// An alert with a confirm, an other and a Cancel.
    Confirm,
    /// An alert with a destructive delete and an other, no Cancel declared.
    Destructive,
    /// An alert with a message alone.
    Message,
    /// The alert with only buttons, and inside it another.
    Nested,
}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    drafts: StateId<Drafts>,
    shows: Shows,
    text: DialogText,
    names: ByPtr<Names>,
}

impl PageView {
    /// A sheet's content: a field, then a button.
    fn sheet_content(&self, ui: &mut Ui<'_>) {
        self.named("name", ui.add(Field.key(id("name"))));
        let button = Button::new(Action::new(self.st, (), press));
        self.named("inside", ui.add(button.key(id("inside"))));
    }

    fn named(&self, name: &'static str, node: Option<NodeId>) -> Option<NodeId> {
        if let Some(node) = node {
            self.names.lock().unwrap().insert(name, node);
        }
        node
    }
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.st);
        let (sheet, alert, inner) = (
            *ui.read(&page.sheet),
            *ui.read(&page.alert),
            *ui.read(&page.inner),
        );
        let st = self.st;
        let text = self.text;
        ui.column().show(|ui| {
            self.named("page", ui.add(Field.key(id("page"))));
            match self.shows {
                Shows::Sheet { enabled } => {
                    let sheet_spec = Sheet::new("Edit", text, Action::new(st, (), ask))
                        .confirm("Save", Action::new(st, (), confirm))
                        .confirm_enabled(enabled)
                        .cancel("Cancel");
                    let root = ui
                        .sheet(&sheet, sheet_spec)
                        .show(|ui| self.sheet_content(ui));
                    self.named("sheet", root);
                }
                Shows::NoDefault => {
                    let sheet_spec =
                        Sheet::new("Edit", text, Action::new(st, (), ask)).cancel("Cancel");
                    let root = ui
                        .sheet(&sheet, sheet_spec)
                        .show(|ui| self.sheet_content(ui));
                    self.named("sheet", root);
                }
                Shows::Confirm => {
                    let alert_spec = Alert::new("Save?", text, Action::new(st, (), closed))
                        .message("Your changes go otherwise.")
                        .confirm("Save", Action::new(st, (), confirm))
                        .other("Don't Save", Action::new(st, (), other))
                        .cancel("Cancel");
                    self.named("alert", ui.alert(&alert, alert_spec));
                }
                Shows::Destructive => {
                    // Its delete carries an id and writes another state than
                    // its dismissal.
                    let alert_spec = Alert::new("Delete?", text, Action::new(st, (), closed))
                        .destructive("Delete", Action::new(self.drafts, 7_u64, delete))
                        .other("Keep", Action::new(st, (), other));
                    self.named("alert", ui.alert(&alert, alert_spec));
                }
                Shows::Message => {
                    let alert_spec = Alert::new("Saved", text, Action::new(st, (), closed));
                    self.named("alert", ui.alert(&alert, alert_spec));
                }
                Shows::Nested => {
                    let alert_spec = Alert::new("Outer", text, Action::new(st, (), closed))
                        .confirm("Go", Action::new(st, (), confirm))
                        .cancel("Cancel");
                    self.named("alert", ui.alert(&alert, alert_spec));
                    let inner_spec = Alert::new("Inner", text, Action::new(st, (), inner_closed))
                        .confirm("Go", Action::new(st, (), confirm));
                    self.named("inner", ui.alert(&inner, inner_spec));
                }
            }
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
    drafts: StateId<Drafts>,
    names: Names,
    /// The Enter presses the hotkey node heard.
    enters: Arc<AtomicU32>,
}

impl Window {
    fn new(shows: Shows, full_keyboard_access: bool) -> Self {
        let mut declared = DeclaredStyles::new();
        let title = declared.declare(&TextStyle::default().font_size(15.0).single_line());
        let body = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let config = Config::default().with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(800, 600, 1.0);
        let (themes, st, drafts) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                sheet: cx.local(PopupState::new()),
                alert: cx.local(PopupState::new()),
                inner: cx.local(PopupState::new()),
                confirms: cx.local(0),
                presses: cx.local(0),
                others: cx.local(0),
                asks: cx.local(0),
                reason: cx.local(None),
                dismissals: cx.local(0),
                undos: cx.local(0),
            });
            let drafts = lease.insert_state(|cx| Drafts {
                deleted: cx.local(None),
            });
            (themes, st, drafts)
        };
        let names = Names::default();
        let view = PageView {
            st,
            drafts,
            shows,
            text: DialogText::new(title, body),
            names: ByPtr::new(Arc::clone(&names)),
        };
        let mut phases = unrooted.root(AppRoot::new(themes, view));
        let enters = Arc::new(AtomicU32::new(0));
        let bare = phases
            .lease()
            .mount(
                None,
                At::End,
                MountSpec::new(NodeKind::of(CatalogId::TEST, 201)),
                BareRoot,
            )
            .unwrap();
        let hotkeys = MountSpec {
            flags: NodeFlags::HOTKEYS,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 200))
        };
        let count = EnterCount(Arc::clone(&enters));
        phases
            .lease()
            .mount(Some(bare), At::End, hotkeys, count)
            .unwrap();
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            st,
            drafts,
            names,
            enters,
        };
        window.phases.set_full_keyboard_access(full_keyboard_access);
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

    fn page<T: Copy>(&mut self, field: fn(&Page) -> &Local<T>) -> T {
        let lease = self.phases.lease();
        *field(lease.state(self.st).unwrap()).get(&lease)
    }

    fn open(&mut self, field: fn(&mut Page) -> &mut Local<PopupState>) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| field(page).edit(marks, PopupState::open));
        self.settle();
    }

    fn focus(&mut self, name: &str) {
        let node = self.node(name);
        self.phases.lease().focus(Some(node));
        self.settle();
    }

    /// `key` pressed (`repeat` for a held key's repeat), then let go
    /// unless it is held.
    fn key_with(&mut self, key: NamedKey, repeat: bool, release: bool) {
        self.key_held(key, Modifiers::NONE, repeat, release);
    }

    /// `key` with `modifiers` pressed (`repeat` for a held key's repeat),
    /// then let go unless it is held.
    fn key_held(&mut self, key: NamedKey, modifiers: Modifiers, repeat: bool, release: bool) {
        let ups: &[bool] = if release { &[true, false] } else { &[true] };
        for &pressed in ups {
            self.pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: repeat && pressed,
                modifiers,
                text: Text::EMPTY,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    fn key(&mut self, key: NamedKey) {
        self.key_with(key, false, true);
    }

    /// A menu-bar command, as the host sends Command-Z.
    fn command(&mut self, command: Command) {
        self.pending.push(Input::Command {
            command,
            text: Text::EMPTY,
            seen: self.phases.clipboard_writes(),
            repeat: false,
            stamp: Stamp::at(Instant::now()),
        });
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    /// `key` pressed and let go twice, in one dispatch: faster than a frame.
    fn key_twice(&mut self, key: NamedKey) {
        for pressed in [true, false, true, false] {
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

    /// `node`'s middle in the window.
    fn middle(&self, node: NodeId) -> Point {
        let [x, y, w, h] = self.phases.abs_rect(node).expect("laid out");
        // `abs_rect` leaves out the offsets an ancestor gives its children:
        // a pop-up's root places its panel with one.
        let [dx, dy] = (self.phases.nodes().ancestors(node).skip(1)).fold([0.0, 0.0], |at, up| {
            let [ox, oy] = self.phases.child_offset(up);
            [at[0] + ox, at[1] + oy]
        });
        Point::new(x + dx + 0.5 * w, y + dy + 0.5 * h)
    }

    /// The primary button pressed (`down`) or let go at `at`, queued.
    fn push_button(&mut self, at: Point, down: bool) {
        let (button, modifiers, stamp) =
            (Pointer::Primary, Modifiers::NONE, Stamp::at(Instant::now()));
        self.pending.push(Input::Move { at, stamp });
        self.pending.push(if down {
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
        });
    }

    /// `key` pressed and let go, queued.
    fn push_key(&mut self, key: NamedKey) {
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
    }

    /// Two frames and their re-tests, all at `at`: a fade started then
    /// does not move on.
    fn settle_at(&mut self, at: Instant) {
        for _ in 0..2 {
            self.phases.dispatch(&mut self.pending, at);
            self.phases.frame_sampled(false, at, &mut self.delta);
            self.delta.reset();
            self.phases.rehover(at);
        }
        self.phases.dispatch(&mut self.pending, at);
    }

    /// Two clicks at `node`'s middle, in one dispatch.
    fn click_twice(&mut self, node: NodeId) {
        let at = self.middle(node);
        let stamp = Stamp::at(Instant::now());
        self.pending.push(Input::Move { at, stamp });
        for _ in 0..2 {
            let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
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
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    /// The controls Tab could stop at (`TAB_CONTROL`) under the pop-up
    /// named `root`, in tree order: its buttons, left to right.
    fn buttons(&self, root: &str) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut out = Vec::new();
        let mut stack = vec![self.node(root)];
        while let Some(at) = stack.pop() {
            if nodes
                .node(at)
                .is_some_and(|n| n.flags().contains(NodeFlags::TAB_CONTROL))
            {
                out.push(at);
            }
            if let Some(children) = nodes.children(at) {
                let mut kids: Vec<_> = children.into_iter().collect();
                kids.reverse();
                stack.extend(kids);
            }
        }
        out
    }

    /// The left edges of `nodes`.
    fn lefts(&self, nodes: &[NodeId]) -> Vec<f32> {
        nodes
            .iter()
            .map(|&n| self.phases.abs_rect(n).expect("laid out")[0])
            .collect()
    }

    /// The Enter presses that reached the last stop.
    fn enters(&self) -> u32 {
        self.enters.load(Ordering::Relaxed)
    }

    fn deleted(&mut self) -> Option<u64> {
        let lease = self.phases.lease();
        *lease.state(self.drafts).unwrap().deleted.get(&lease)
    }

    fn open_alert(&mut self) -> bool {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().alert.get(&lease).is_open()
    }
}

/// Enter goes to the focused control first, then to the sheet's
/// default; one of them runs, once. Confirm leaves the sheet open.
#[test]
fn enter_goes_to_the_focused_button_and_else_to_the_default() {
    let mut w = Window::new(Shows::Sheet { enabled: true }, true);
    w.open(|page| &mut page.sheet);
    assert_eq!(w.phases.focused(), Some(w.node("name")), "the first field");
    w.key(NamedKey::Enter);
    assert_eq!((w.page(|p| &p.confirms), w.page(|p| &p.presses)), (1, 0));
    assert!(w.page(|p| &p.sheet).is_open(), "confirm does not close it");
    w.focus("inside");
    w.key(NamedKey::Enter);
    assert_eq!((w.page(|p| &p.confirms), w.page(|p| &p.presses)), (1, 1));
    // The buttons: the content's, then Cancel, then the default trailing.
    let buttons = w.buttons("sheet");
    assert_eq!(buttons.len(), 3);
    assert_eq!(buttons[0], w.node("inside"));
    let lefts = w.lefts(&buttons[1..]);
    assert!(lefts[0] < lefts[1], "Cancel before the default: {lefts:?}");
    // A focused default presses itself: one run.
    let save = buttons[2];
    w.phases.lease().focus(Some(save));
    w.settle();
    w.key(NamedKey::Enter);
    assert_eq!(w.page(|p| &p.confirms), 2);
}

/// A held Enter runs the sheet's default once: the host took its press,
/// and its repeats press nothing. One held from before an alert opened
/// presses nothing in it.
#[test]
fn a_held_enter_runs_the_default_once() {
    let mut w = Window::new(Shows::Sheet { enabled: true }, true);
    w.open(|page| &mut page.sheet);
    w.key_with(NamedKey::Enter, false, false);
    w.key_with(NamedKey::Enter, true, false);
    w.key_with(NamedKey::Enter, true, true);
    assert_eq!(w.page(|p| &p.confirms), 1, "repeats press nothing");
    let mut w = Window::new(Shows::Confirm, false);
    w.focus("page");
    w.key_with(NamedKey::Enter, false, false);
    w.open(|page| &mut page.alert);
    w.key_with(NamedKey::Enter, true, false);
    w.key_with(NamedKey::Enter, true, true);
    assert!(w.open_alert(), "held from before it opened");
    assert_eq!(w.page(|p| &p.confirms), 0);
}

/// A default that is off takes Enter and runs nothing: the app's shortcuts
/// do not hear it. A sheet with no default, and Shift-Enter, pass it on.
#[test]
fn an_off_default_takes_enter_and_none_passes_it_on() {
    let mut w = Window::new(Shows::Sheet { enabled: false }, true);
    w.open(|page| &mut page.sheet);
    w.key(NamedKey::Enter);
    assert_eq!(w.page(|p| &p.confirms), 0, "an off default");
    assert!(w.page(|p| &p.sheet).is_open());
    assert_eq!(w.enters(), 0, "taken");
    let mut w = Window::new(Shows::NoDefault, true);
    w.open(|page| &mut page.sheet);
    w.key(NamedKey::Enter);
    assert_eq!(w.enters(), 1, "no default: on to the shortcuts");
    let mut w = Window::new(Shows::Sheet { enabled: true }, true);
    w.open(|page| &mut page.sheet);
    w.key_held(NamedKey::Enter, Modifiers::SHIFT, false, true);
    assert_eq!((w.page(|p| &p.confirms), w.enters()), (0, 1), "Shift-Enter");
}

/// A sheet's Escape and Cancel ask, with `Reason::Cancel`, and
/// close nothing; the owner closes it.
#[test]
fn escape_and_cancel_only_ask() {
    let mut w = Window::new(Shows::Sheet { enabled: true }, true);
    w.open(|page| &mut page.sheet);
    w.key(NamedKey::Escape);
    assert_eq!(w.page(|p| &p.asks), 1);
    assert_eq!(w.page(|p| &p.reason), Some(Reason::Cancel));
    assert!(w.page(|p| &p.sheet).is_open());
    let cancel = w.buttons("sheet")[1];
    w.phases.lease().focus(Some(cancel));
    w.settle();
    w.key(NamedKey::Space);
    assert_eq!(w.page(|p| &p.asks), 2, "Cancel asks as Escape does");
    assert_eq!(w.page(|p| &p.confirms), 0);
    let shown = w.phases.popups();
    assert_eq!((shown.open, shown.latched), (1, 0), "an ask closes nothing");
}

/// An alert of buttons alone. Without Full Keyboard Access its root
/// has the focus, Enter runs the default and closes it, Escape cancels; with
/// it, the focus starts on the default.
#[test]
fn an_alert_of_buttons_takes_enter_and_escape_at_its_root() {
    for fka in [false, true] {
        let mut w = Window::new(Shows::Confirm, fka);
        w.focus("page");
        w.open(|page| &mut page.alert);
        let buttons = w.buttons("alert");
        assert_eq!(buttons.len(), 3, "other, Cancel, Save");
        let lefts = w.lefts(&buttons);
        assert!(lefts[0] < lefts[1] && lefts[1] < lefts[2], "{lefts:?}");
        let focus = w.phases.focused();
        if fka {
            assert_eq!(focus, Some(buttons[2]), "the default");
        } else {
            assert_eq!(focus, Some(w.node("alert")), "its root");
        }
        w.key(NamedKey::Enter);
        assert_eq!(w.page(|p| &p.confirms), 1, "fka {fka}");
        assert!(!w.open_alert(), "any button closes it");
        assert_eq!(w.page(|p| &p.reason), Some(Reason::Chosen));
        assert_eq!(w.phases.focused(), Some(w.node("page")), "given back");
        w.open(|page| &mut page.alert);
        w.key(NamedKey::Escape);
        assert!(!w.open_alert());
        assert_eq!(w.page(|p| &p.reason), Some(Reason::Cancel));
        assert_eq!((w.page(|p| &p.confirms), w.page(|p| &p.others)), (1, 0));
    }
}

/// The other button runs its action, then closes the alert.
#[test]
fn the_other_button_runs_and_closes() {
    let mut w = Window::new(Shows::Confirm, true);
    w.open(|page| &mut page.alert);
    let other = w.buttons("alert")[0];
    w.phases.lease().focus(Some(other));
    w.settle();
    w.key(NamedKey::Space);
    assert_eq!((w.page(|p| &p.others), w.page(|p| &p.confirms)), (1, 0));
    assert!(!w.open_alert());
    assert_eq!(w.page(|p| &p.reason), Some(Reason::Chosen));
}

/// A destructive alert gets a Cancel. Without Full Keyboard Access Enter,
/// a held Enter and Space press nothing (Enter is taken) and Escape
/// cancels; with it the focus starts on Cancel, not at the first Tab stop,
/// and Enter presses Cancel. Its delete carries an id and writes another
/// state.
#[test]
fn a_destructive_alert_has_no_default() {
    for fka in [false, true] {
        let mut w = Window::new(Shows::Destructive, fka);
        w.open(|page| &mut page.alert);
        let buttons = w.buttons("alert");
        assert_eq!(buttons.len(), 3, "Keep, Cancel, Delete");
        if fka {
            assert_eq!(w.phases.focused(), Some(buttons[1]), "on Cancel");
            w.key(NamedKey::Enter);
        } else {
            w.key(NamedKey::Enter);
            w.key_with(NamedKey::Enter, false, false);
            w.key_with(NamedKey::Enter, true, true);
            w.key(NamedKey::Space);
            assert!(w.open_alert(), "nothing pressed");
            assert_eq!(w.enters(), 0, "Enter taken");
            w.key(NamedKey::Escape);
        }
        assert!(!w.open_alert(), "fka {fka}");
        assert_eq!(w.page(|p| &p.reason), Some(Reason::Cancel));
        assert_eq!((w.deleted(), w.page(|p| &p.others)), (None, 0));
    }
    // Delete itself: its id, in the other state, then the alert closes.
    let mut w = Window::new(Shows::Destructive, true);
    w.open(|page| &mut page.alert);
    let delete = w.buttons("alert")[2];
    w.phases.lease().focus(Some(delete));
    w.settle();
    w.key(NamedKey::Enter);
    assert_eq!(w.deleted(), Some(7));
    assert!(!w.open_alert());
}

/// An opening is answered once: two Enters in one dispatch run the
/// default once and close the alert once, with Full Keyboard Access off
/// (the root takes Enter) and on (the default button does); so do two
/// clicks on a button.
#[test]
fn two_answers_in_one_dispatch_run_the_alert_once() {
    for fka in [false, true] {
        let mut w = Window::new(Shows::Confirm, fka);
        w.focus("page");
        w.open(|page| &mut page.alert);
        w.key_twice(NamedKey::Enter);
        assert_eq!(w.page(|p| &p.confirms), 1, "fka {fka}");
        assert_eq!(w.page(|p| &p.dismissals), 1, "fka {fka}");
        assert_eq!(w.page(|p| &p.reason), Some(Reason::Chosen));
        assert!(!w.open_alert());
        assert_eq!(w.phases.focused(), Some(w.node("page")), "given back");
    }
    let mut w = Window::new(Shows::Confirm, false);
    w.open(|page| &mut page.alert);
    let other = w.buttons("alert")[0];
    w.click_twice(other);
    assert_eq!((w.page(|p| &p.others), w.page(|p| &p.confirms)), (1, 0));
    assert_eq!(w.page(|p| &p.dismissals), 1);
    assert!(!w.open_alert());
}

/// Command-Z under an alert of buttons, with Full Keyboard Access off and
/// the focus on its root: the app's edit behind it is out of reach (a
/// beep), the alert stays and runs nothing. Closed, the edit is in reach.
#[test]
fn undo_under_an_alert_of_buttons_reaches_no_app_edit() {
    let mut w = Window::new(Shows::Confirm, false);
    w.focus("page");
    let st = w.st;
    w.phases.lease().undo_push(Edit(st));
    w.open(|page| &mut page.alert);
    assert_eq!(w.phases.focused(), Some(w.node("alert")), "its root");
    w.command(Command::Undo);
    assert_eq!(w.page(|p| &p.undos), 0, "the app is out of reach");
    assert!(w.phases.take_beep(), "nothing in reach undoes");
    assert!(w.open_alert(), "Undo closes no alert");
    assert_eq!(w.page(|p| &p.confirms), 0);
    w.key(NamedKey::Escape);
    assert!(!w.open_alert());
    w.command(Command::Undo);
    assert_eq!(w.page(|p| &p.undos), 1, "in reach again");
}

/// An alert with a message alone has one OK, its default.
#[test]
fn a_message_alone_gets_an_ok() {
    let mut w = Window::new(Shows::Message, false);
    w.open(|page| &mut page.alert);
    assert_eq!(w.buttons("alert").len(), 1);
    w.key(NamedKey::Enter);
    assert!(!w.open_alert());
    assert_eq!(w.page(|p| &p.reason), Some(Reason::Chosen));
}

/// A page field has the focus; an alert of buttons opens, and one
/// over it; both close; the field has the focus back. With Full Keyboard
/// Access off and on.
#[test]
fn two_alerts_of_buttons_give_the_focus_back() {
    for fka in [false, true] {
        let mut w = Window::new(Shows::Nested, fka);
        w.focus("page");
        w.open(|page| &mut page.alert);
        w.open(|page| &mut page.inner);
        w.key(NamedKey::Enter);
        assert_eq!(w.page(|p| &p.confirms), 1, "the inner's default, fka {fka}");
        assert!(!w.page(|p| &p.inner).is_open() && w.open_alert());
        w.key(NamedKey::Escape);
        assert!(!w.open_alert());
        assert_eq!(w.phases.focused(), Some(w.node("page")), "fka {fka}");
    }
}

/// A press held on a lower alert's button and let go after the app opens
/// another alert over it answers the lower one, its own: the newer one
/// stays.
#[test]
fn a_press_held_under_a_newer_alert_answers_its_own() {
    let mut w = Window::new(Shows::Nested, false);
    w.open(|page| &mut page.alert);
    let go = w.buttons("alert")[1];
    let at = w.middle(go);
    w.push_button(at, true);
    w.phases.dispatch(&mut w.pending, Instant::now());
    w.settle();
    w.open(|page| &mut page.inner);
    assert!(
        w.page(|p| &p.inner).is_open(),
        "control: the newer alert is up"
    );
    w.push_button(at, false);
    w.phases.dispatch(&mut w.pending, Instant::now());
    w.settle();
    assert_eq!(w.page(|p| &p.confirms), 1, "the lower alert's Go ran");
    assert!(!w.open_alert(), "the lower alert answered");
    assert!(w.page(|p| &p.inner).is_open(), "the newer one stays");
}

/// While an answered alert fades, a press on the one below answers that
/// one: in the dispatch that answered the upper, and in a later one while
/// it fades.
#[test]
fn under_a_fading_alert_the_one_below_answers() {
    for later in [false, true] {
        let mut w = Window::new(Shows::Nested, false);
        w.open(|page| &mut page.alert);
        w.open(|page| &mut page.inner);
        let go = w.buttons("alert")[1];
        let at = w.middle(go);
        let t0 = Instant::now();
        w.push_key(NamedKey::Enter);
        if later {
            w.settle_at(t0);
            assert!(
                w.phases.nodes().contains(w.node("inner")),
                "control: the upper fades"
            );
        }
        w.push_button(at, true);
        w.push_button(at, false);
        w.settle_at(t0);
        assert_eq!(w.page(|p| &p.confirms), 2, "both Go's ran, later {later}");
        assert!(!w.open_alert(), "the lower answered, later {later}");
    }
}

/// Escape, then Enter: Escape answers the alert, so the Enter runs
/// nothing, on a focused Delete with Full Keyboard Access on and at the
/// root's default with it off; the alert closes once, with Cancel (F-944).
/// In one dispatch, and in two before a frame (a window dispatches what
/// waits before an app event): the answer holds for the alert's life, not
/// for a dispatch, as a sheet's ask does.
#[test]
fn escape_then_enter_on_an_alert_runs_nothing() {
    for (fka, split) in [(true, false), (false, false), (true, true), (false, true)] {
        let shows = if fka {
            Shows::Destructive
        } else {
            Shows::Confirm
        };
        let mut w = Window::new(shows, fka);
        w.open(|page| &mut page.alert);
        if fka {
            let delete = w.buttons("alert")[2];
            w.phases.lease().focus(Some(delete));
            w.settle();
            assert_eq!(w.phases.focused(), Some(delete), "control: on Delete");
        } else {
            assert_eq!(w.phases.focused(), Some(w.node("alert")), "its root");
        }
        w.push_key(NamedKey::Escape);
        if split {
            let t = Instant::now();
            w.phases.dispatch(&mut w.pending, t);
            w.push_key(NamedKey::Enter);
            // A later sample, as the next dispatch has.
            let mut later = Instant::now();
            while later <= t {
                later = Instant::now();
            }
            w.phases.dispatch(&mut w.pending, later);
        } else {
            w.push_key(NamedKey::Enter);
            w.phases.dispatch(&mut w.pending, Instant::now());
        }
        w.settle();
        assert_eq!(w.deleted(), None, "no Delete, fka {fka}, split {split}");
        assert_eq!(
            w.page(|p| &p.confirms),
            0,
            "no default, fka {fka}, split {split}"
        );
        assert_eq!(w.page(|p| &p.reason), Some(Reason::Cancel));
        assert_eq!(w.page(|p| &p.dismissals), 1, "once, fka {fka}");
        assert!(!w.open_alert());
    }
}

/// Escape, then Enter, on a sheet: the cancel only asks, and the confirm
/// waits for the next frame, the one that builds the app's answer, so a
/// sheet its app closes on Cancel never confirms after it: in one
/// dispatch, and in two before that frame (a window dispatches what waits
/// before an app event, and each input as it comes while it is covered).
/// This app keeps it open: the next Enter after that frame confirms. With
/// Full Keyboard Access off (Enter from the field, at the root) and on (on
/// the focused Save).
#[test]
fn a_sheets_confirm_waits_for_the_frame_after_its_cancel() {
    for (fka, split) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut w = Window::new(Shows::Sheet { enabled: true }, fka);
        w.open(|page| &mut page.sheet);
        if fka {
            let save = *w.buttons("sheet").last().expect("Save");
            w.phases.lease().focus(Some(save));
            w.settle();
            assert_eq!(w.phases.focused(), Some(save), "control: on Save");
        }
        w.push_key(NamedKey::Escape);
        if split {
            let t = Instant::now();
            w.phases.dispatch(&mut w.pending, t);
            w.push_key(NamedKey::Enter);
            // A later sample, as the next dispatch has.
            w.phases
                .dispatch(&mut w.pending, t + Duration::from_millis(1));
        } else {
            w.push_key(NamedKey::Enter);
            w.phases.dispatch(&mut w.pending, Instant::now());
        }
        w.settle();
        let at = format!("fka {fka}, split {split}");
        assert_eq!(w.page(|p| &p.asks), 1, "asked, {at}");
        assert_eq!(w.page(|p| &p.reason), Some(Reason::Cancel));
        assert_eq!(w.page(|p| &p.confirms), 0, "no confirm after it, {at}");
        w.key(NamedKey::Enter);
        assert_eq!(
            w.page(|p| &p.confirms),
            1,
            "kept open: the next Enter, {at}"
        );
    }
}
