//! Text fields in a sheet: Enter goes to the focused field first, and a
//! field that commits on Enter passes a clean commit on, so one Enter saves
//! the sheet with the new value in it; an invalid draft keeps it and shows
//! its error. On a page the same fields keep Enter. Escape in an edited
//! field puts the old value back, and the next one asks the sheet.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Event, Handled, Input, Key, Modifiers, NamedKey, Pass, Pending, Point,
    Stamp, Text,
};
use kui_core::layout::Size;
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::numeric::Fixed;
use kui_core::overlay::Reason;
use kui_core::phase::{
    Action, ActionCx, Body, Config, EventCx, MeasureCx, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::slots::At;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::{
    AppRoot, Component, DialogText, Dismissed, FieldState, NumField, NumFieldState, PopupState,
    Sheet, TextField, Ui, Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 128,
};

kui_core::state! {
    struct Form {
        sheet: Local<PopupState>,
        /// A number field that is not in entry mode, and one that is.
        amount: NumFieldState,
        count: NumFieldState,
        /// A text field in entry mode, one in entry mode with an action of
        /// its own, and a plain one.
        name: FieldState,
        note: FieldState,
        plain: FieldState,
        /// A number field on the page beside the sheet.
        page: NumFieldState,
        /// The note field's own action.
        submits: Local<u32>,
        /// The fields are in the sheet, or on the page.
        in_sheet: Local<bool>,
        /// The sheet's saves, and what the last one read.
        saves: Local<u32>,
        saved: Local<Option<(String, String, String)>>,
        /// The sheet's dismissals heard (it stays open).
        asks: Local<u32>,
    }
}

/// The sheet's save: what its fields hold now.
fn save(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |state, marks| {
        let amount = state.amount.value.current().value().to_string();
        let count = state.count.value.current().value().to_string();
        let name = state.name.value.current().text().to_owned();
        state.saves.edit(marks, |n| *n += 1);
        state
            .saved
            .edit(marks, |saved| *saved = Some((amount, count, name)));
    });
}

fn submit(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |state, marks| state.submits.edit(marks, |n| *n += 1));
}

fn ask(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), _: Dismissed) {
    cx.update(form, |state, marks| state.asks.edit(marks, |n| *n += 1));
}

#[derive(PartialEq)]
struct FormScreen {
    form: StateId<Form>,
    style: StyleId,
    text: DialogText,
}

impl FormScreen {
    fn fields(&self, ui: &mut Ui<'_>) {
        let (form, style) = (self.form, self.style);
        ui.add(
            NumField::of(Form::amount(form), style)
                .clamp(Fixed::new(0, 0), Fixed::new(1_000, 0))
                .select_on_focus(true),
        );
        ui.add(
            NumField::of(Form::count(form), style)
                .clamp(Fixed::new(0, 0), Fixed::new(99, 0))
                .entry(true),
        );
        ui.add(TextField::of(Form::name(form), style).entry(true));
        ui.add(
            TextField::of(Form::note(form), style)
                .entry(true)
                .on_submit(Action::new(form, (), submit)),
        );
        ui.add(TextField::of(Form::plain(form), style));
    }
}

impl Component for FormScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let form = self.form;
        let page = ui.state(form);
        let (sheet, in_sheet) = (*ui.read(&page.sheet), *ui.read(&page.in_sheet));
        ui.column().gap(8.0).show(|ui| {
            if in_sheet {
                let spec = Sheet::new("Edit", self.text, Action::new(form, (), ask))
                    .confirm("Save", Action::new(form, (), save))
                    .cancel("Cancel");
                ui.sheet(&sheet, spec).show(|ui| {
                    self.fields(ui);
                    ui.add(Grip);
                });
                ui.add(NumField::of(Form::page(form), self.style));
            } else {
                self.fields(ui);
            }
        });
    }
}

/// A 40x20 grip in the sheet that takes the pointer at a press, and so
/// hears each key first while it holds it (it has `KEYS`): at an Enter
/// it closes its sheet, as a chosen answer, and passes the key on.
#[derive(PartialEq)]
struct Grip;

struct GripBody;

impl Body for GripBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::Down { .. } => {
                cx.capture();
                Handled::Yes
            }
            Event::Key {
                key: Key::Named(NamedKey::Enter),
                pressed: true,
                ..
            } => {
                let node = cx.node();
                assert!(cx.lease().answer_modal(node, Reason::Chosen));
                Handled::No
            }
            _ => Handled::No,
        }
    }
}

impl Widget for Grip {
    type Body = GripBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::KEYS | NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> GripBody {
        GripBody
    }
}

/// The window's hotkey node: it counts the Enter presses that reach the
/// last stop, the ones no field and no pop-up took.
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

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// The fields, in tree order, the page's last.
const AMOUNT: usize = 0;
const COUNT: usize = 1;
const NAME: usize = 2;
const NOTE: usize = 3;
const PLAIN: usize = 4;
/// Beside a sheet: the number field on the page.
const PAGE: usize = 5;

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    form: StateId<Form>,
    /// The Enter presses the hotkey node heard.
    enters: Arc<AtomicU32>,
}

impl Window {
    /// The fields in an open sheet (`in_sheet`), or on the page.
    fn new(in_sheet: bool) -> Self {
        let mut declared = DeclaredStyles::new();
        // The fields' style: one line, never cut.
        let line = TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible);
        let style = declared.declare(&line);
        let title = declared.declare(&TextStyle::default().font_size(15.0).single_line());
        let config = Config::default().with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(800, 600, 1.0);
        let (themes, form) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let form = lease.insert_state(|cx| Form {
                sheet: cx.local(PopupState::new()),
                amount: NumFieldState::new(cx, Fixed::new(100, 0)),
                count: NumFieldState::new(cx, Fixed::new(3, 0)),
                name: FieldState::with_text(cx, "kettle"),
                note: FieldState::with_text(cx, "memo"),
                plain: FieldState::with_text(cx, "tag"),
                page: NumFieldState::new(cx, Fixed::new(1, 0)),
                submits: cx.local(0),
                in_sheet: cx.local(in_sheet),
                saves: cx.local(0),
                saved: cx.local(None),
                asks: cx.local(0),
            });
            (themes, form)
        };
        let view = FormScreen {
            form,
            style,
            text: DialogText::new(title, style),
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
            form,
            enters,
        };
        window.settle();
        if in_sheet {
            window.phases.lease().update(form, |state, marks| {
                state.sheet.edit(marks, PopupState::open)
            });
            window.settle();
        }
        assert_eq!(window.fields().len(), if in_sheet { 6 } else { 5 });
        window
    }

    /// One frame sampled at `now` and a dispatch, as a window runs them: a
    /// pop-up closed before it starts fading at `now` and still fades after
    /// it (an unsampled frame would end the fade in the same pass).
    fn frame_once(&mut self) {
        let now = Instant::now();
        self.phases.frame_sampled(false, now, &mut self.delta);
        self.delta.reset();
        self.phases.dispatch(&mut self.pending, now);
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

    /// The fields, in tree order: the nodes that take typing; the page's
    /// (the first root's) last.
    fn fields(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut page = Vec::new();
        let mut found = Vec::new();
        for (index, root) in nodes.roots().iter().enumerate() {
            let found = if index == 0 { &mut page } else { &mut found };
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                let flags = nodes.node(node).expect("mounted").flags();
                if flags.contains(NodeFlags::TEXT_ENTRY) {
                    found.push(node);
                }
                let kids: Vec<_> = nodes.children(node).expect("mounted").iter().collect();
                stack.extend(kids.into_iter().rev());
            }
        }
        found.append(&mut page);
        found
    }

    /// The sheet's grip: the one node under the sheet's root (the last
    /// root) with `KEYS` and `POINTER` that is no root.
    fn grip(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let both = NodeFlags::KEYS | NodeFlags::POINTER;
        let mut found = Vec::new();
        let mut stack = vec![nodes.roots().iter().next_back().expect("the sheet's root")];
        while let Some(node) = stack.pop() {
            let entry = nodes.node(node).expect("mounted");
            if entry.parent().is_some() && entry.flags().contains(both) {
                found.push(node);
            }
            stack.extend(nodes.children(node).expect("mounted").iter());
        }
        assert_eq!(found.len(), 1, "one grip");
        found[0]
    }

    /// `node`'s middle, in the window.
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

    /// The pointer pressed on the grip, and held.
    fn hold_grip(&mut self) {
        let at = self.middle(self.grip());
        let stamp = Stamp::at(Instant::now());
        self.pending.push(Input::Move { at, stamp });
        self.pending.push(Input::Down {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        });
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    fn focus(&mut self, field: usize) {
        let node = self.fields()[field];
        self.phases.lease().focus(Some(node));
        self.settle();
        assert_eq!(self.phases.focused(), Some(node));
    }

    fn send(&mut self, key: Key, text: &str) {
        self.send_with(key, text, Modifiers::NONE, 0);
    }

    /// A press with `modifiers`, held for `repeats` repeats, then let go.
    fn send_with(&mut self, key: Key, text: &str, modifiers: Modifiers, repeats: usize) {
        let presses = (0..=repeats).map(|at| (true, at > 0));
        for (pressed, repeat) in presses.chain([(false, false)]) {
            let text = if pressed {
                self.pending.text(text)
            } else {
                Text::EMPTY
            };
            self.pending.push(Input::Key {
                key,
                code: None,
                pressed,
                repeat,
                modifiers,
                text,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    fn key(&mut self, key: NamedKey) {
        self.send(Key::Named(key), "");
    }

    /// Each of `keys` pressed and let go, all in one dispatch, then two
    /// frames.
    fn keys_at_once(&mut self, keys: &[NamedKey]) {
        for &key in keys {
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
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.send(Key::Character(c), c.encode_utf8(&mut [0; 4]));
        }
    }

    fn form<T: Clone>(&mut self, field: fn(&Form) -> &Local<T>) -> T {
        let lease = self.phases.lease();
        field(lease.state(self.form).unwrap()).get(&lease).clone()
    }

    /// What the fields show: the amount, the count and the name.
    fn texts(&mut self) -> (String, String, String) {
        let lease = self.phases.lease();
        let form = lease.state(self.form).unwrap();
        (
            form.amount.text(&lease).to_owned(),
            form.count.text(&lease).to_owned(),
            form.name.text(&lease).to_owned(),
        )
    }

    fn amount_error(&mut self) -> bool {
        let lease = self.phases.lease();
        let form = lease.state(self.form).unwrap();
        form.amount.value.get(&lease).error().is_some()
    }

    fn count_error(&mut self) -> bool {
        let lease = self.phases.lease();
        let form = lease.state(self.form).unwrap();
        form.count.value.get(&lease).error().is_some()
    }

    fn enters(&self) -> u32 {
        self.enters.load(Ordering::Relaxed)
    }
}

fn saved(amount: &str, count: &str, name: &str) -> (String, String, String) {
    (amount.to_owned(), count.to_owned(), name.to_owned())
}

/// In a sheet, one Enter in a number field commits the new number and
/// saves the sheet with it; so does one in an entry-mode number field,
/// which gives up the focus, and one in an entry-mode text field.
#[test]
fn one_enter_in_a_field_commits_and_saves_the_sheet() {
    let mut w = Window::new(true);
    w.focus(AMOUNT);
    w.type_text("250");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.saves), 1);
    assert_eq!(w.form(|f| &f.saved), Some(saved("250", "3", "kettle")));
    w.focus(COUNT);
    w.type_text("7");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.saves), 2, "after the focus left the field");
    assert_eq!(w.form(|f| &f.saved), Some(saved("250", "7", "kettle")));
    assert_eq!(w.phases.focused(), None);
    w.focus(NAME);
    w.type_text("pot");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.saves), 3);
    assert_eq!(w.form(|f| &f.saved), Some(saved("250", "7", "pot")));
    assert_eq!(w.form(|f| &f.asks), 0);
    assert_eq!(w.enters(), 0, "the sheet took each");
}

/// An Enter with nothing typed commits nothing and saves the sheet as it
/// stands, from each kind of field.
#[test]
fn an_enter_with_nothing_typed_saves_the_sheet() {
    let mut w = Window::new(true);
    let texts = w.texts();
    for (field, saves) in [(AMOUNT, 1), (COUNT, 2), (NAME, 3)] {
        w.focus(field);
        w.key(NamedKey::Enter);
        assert_eq!(w.form(|f| &f.saves), saves, "field {field}");
    }
    assert_eq!(w.form(|f| &f.saved), Some(texts));
    assert_eq!(w.enters(), 0, "the sheet took each");
}

/// An invalid draft keeps Enter: the sheet is not saved, and the field
/// shows its error.
#[test]
fn an_invalid_draft_keeps_enter_and_the_sheet() {
    let mut w = Window::new(true);
    w.focus(AMOUNT);
    w.type_text("5000");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.saves), 0);
    assert!(w.amount_error(), "past the clamp");
    let count = w.fields()[COUNT];
    w.focus(COUNT);
    w.type_text("500");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.saves), 0, "nor one in entry mode");
    assert!(w.count_error(), "past the clamp");
    assert_eq!(w.phases.focused(), Some(count), "it keeps the focus");
    assert!(w.form(|f| &f.sheet).is_open());
    assert_eq!(w.enters(), 0);
}

/// An entry-mode text field with an action of its own keeps Enter in a
/// sheet, as in AppKit; a plain one passes it on, so the sheet saves.
#[test]
fn a_field_with_its_own_action_keeps_enter_and_a_plain_one_passes_it() {
    let mut w = Window::new(true);
    w.focus(NOTE);
    w.type_text("x");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.submits), 1);
    assert_eq!(w.form(|f| &f.saves), 0, "its own action only");
    w.focus(PLAIN);
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.saves), 1);
    assert_eq!(w.form(|f| &f.submits), 1);
    assert_eq!(w.enters(), 0, "the sheet took it");
}

/// A held Enter in a number field saves the sheet once; Shift-Enter saves
/// nothing.
#[test]
fn a_held_enter_saves_once_and_shift_enter_not_at_all() {
    let mut w = Window::new(true);
    w.focus(AMOUNT);
    w.type_text("250");
    w.send_with(Key::Named(NamedKey::Enter), "", Modifiers::NONE, 3);
    assert_eq!(w.form(|f| &f.saves), 1, "the press, not its repeats");
    w.send_with(Key::Named(NamedKey::Enter), "", Modifiers::SHIFT, 0);
    assert_eq!(w.form(|f| &f.saves), 1);
}

/// A held Enter in a text field saves the sheet once, from one in entry
/// mode and from a plain one: its repeats run nothing (F-981).
#[test]
fn a_held_enter_in_a_text_field_saves_once() {
    let mut w = Window::new(true);
    w.focus(NAME);
    w.type_text("pot");
    w.send_with(Key::Named(NamedKey::Enter), "", Modifiers::NONE, 3);
    assert_eq!(w.form(|f| &f.saves), 1, "the press, not its repeats");
    assert_eq!(w.form(|f| &f.saved), Some(saved("100", "3", "pot")));
    w.focus(PLAIN);
    w.send_with(Key::Named(NamedKey::Enter), "", Modifiers::NONE, 3);
    assert_eq!(
        w.form(|f| &f.saves),
        2,
        "a plain field's press, not its repeats"
    );
    assert_eq!(w.enters(), 0, "the sheet took each");
}

/// A field whose sheet closed earlier in the same input keeps its Enter,
/// as a field on the page does (F-981). The grip holds the pointer, so it
/// hears the Enter first: it closes the sheet, whose root turns inert at
/// once, and passes the key on to the focused field, which finds no open
/// sheet. So the Enter commits the field, saves nothing and reaches no
/// hotkey.
#[test]
fn a_field_keeps_enter_once_its_sheet_closed_in_the_same_input() {
    let mut w = Window::new(true);
    w.hold_grip();
    w.focus(AMOUNT);
    w.type_text("250");
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.asks), 1, "control: the grip closed the sheet");
    assert_eq!(w.form(|f| &f.saves), 0, "the field kept the Enter");
    assert_eq!(w.enters(), 0, "and it reached no hotkey");
    assert_eq!(w.texts().0, "250", "it committed");
}

/// A plain field passes its Enter on, whether or not its sheet is open:
/// a sheet the grip closed earlier in the same input runs no default on
/// it. Its root takes the key, so it reaches no hotkey either.
#[test]
fn a_sheet_closed_earlier_in_the_same_input_saves_nothing_on_enter() {
    let mut w = Window::new(true);
    w.hold_grip();
    w.focus(PLAIN);
    w.key(NamedKey::Enter);
    assert_eq!(w.form(|f| &f.asks), 1, "control: the grip closed the sheet");
    assert_eq!(w.form(|f| &f.saves), 0, "a closed sheet saves nothing");
    assert_eq!(w.enters(), 0, "and the Enter reached no hotkey");
}

/// While a closed sheet fades out, a number field on the page keeps Enter
/// again: the press reaches no default and no hotkey.
#[test]
fn a_fading_sheet_gives_the_page_field_its_enter_back() {
    let mut w = Window::new(true);
    let page = w.fields()[PAGE];
    let form = w.form;
    w.phases.lease().update(form, |state, marks| {
        state.sheet.edit(marks, PopupState::close)
    });
    w.phases.lease().focus(Some(page));
    w.frame_once();
    assert!(w.phases.nodes().has_modal(), "the sheet still fades out");
    assert_eq!(w.fields().len(), 6, "its fields with it");
    assert_eq!(w.phases.focused(), Some(page));
    w.key(NamedKey::Enter);
    assert_eq!(w.phases.focused(), Some(page));
    assert_eq!(w.enters(), 0, "the field kept it");
    assert_eq!(w.form(|f| &f.saves), 0);
}

/// On a page the same fields keep Enter: it commits and goes no further.
#[test]
fn on_a_page_the_fields_keep_enter() {
    let mut w = Window::new(false);
    w.focus(AMOUNT);
    w.type_text("250");
    w.key(NamedKey::Enter);
    w.focus(COUNT);
    w.type_text("7");
    w.key(NamedKey::Enter);
    w.focus(NAME);
    w.type_text("pot");
    w.key(NamedKey::Enter);
    assert_eq!(w.texts(), ("250".into(), "7".into(), "pot".into()));
    assert_eq!(w.enters(), 0, "no Enter passed a field");
}

/// An Escape that asks the sheet, then an Enter in a field, in one
/// dispatch: the field commits and passes the Enter on, and the sheet,
/// asked to close, takes it and saves nothing. After the frame that builds
/// the owner's answer (here, the sheet stays open), Enter saves again.
#[test]
fn an_enter_after_the_sheets_escape_saves_nothing_until_a_frame() {
    let mut w = Window::new(true);
    for field in [AMOUNT, NAME] {
        let (asks, saves) = (w.form(|f| &f.asks), w.form(|f| &f.saves));
        w.focus(field);
        w.keys_at_once(&[NamedKey::Escape, NamedKey::Enter]);
        assert_eq!(w.form(|f| &f.asks), asks + 1, "field {field}: asked");
        assert_eq!(w.form(|f| &f.saves), saves, "field {field}: held");
        assert_eq!(w.enters(), 0, "field {field}: the sheet took it");
        w.focus(field);
        w.key(NamedKey::Enter);
        assert_eq!(
            w.form(|f| &f.saves),
            saves + 1,
            "field {field}: a frame later"
        );
    }
}

/// Escape in an edited field puts the old value back (a field in entry
/// mode lets the focus go, as on a page); the next one asks the sheet. In
/// a field with nothing to put back, the first one asks.
#[test]
fn escape_puts_the_old_value_back_then_asks_the_sheet() {
    let mut w = Window::new(true);
    for (field, edit) in [(AMOUNT, "9"), (COUNT, "8"), (NAME, "x")] {
        let asks = w.form(|f| &f.asks);
        let before = w.texts();
        let node = w.fields()[field];
        w.focus(field);
        w.type_text(edit);
        assert_ne!(w.texts(), before, "field {field}");
        w.key(NamedKey::Escape);
        assert_eq!(w.texts(), before, "field {field}: put back");
        assert_eq!(
            w.phases.focused() == Some(node),
            field == AMOUNT,
            "field {field}: one in entry mode lets the focus go, as on a page"
        );
        assert_eq!(
            w.form(|f| &f.asks),
            asks,
            "field {field}: one Escape, one step"
        );
        w.key(NamedKey::Escape);
        assert_eq!(w.form(|f| &f.asks), asks + 1, "field {field}: asked");
        w.focus(field);
        w.key(NamedKey::Escape);
        assert_eq!(
            w.form(|f| &f.asks),
            asks + 2,
            "field {field}: nothing to put back"
        );
    }
    assert!(w.form(|f| &f.sheet).is_open(), "an ask closes nothing");
    assert_eq!(w.form(|f| &f.saves), 0);
}
