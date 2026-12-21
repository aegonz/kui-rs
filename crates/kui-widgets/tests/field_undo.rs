//! Undo and Redo at the text fields: the key does what the Edit menu
//! names. A plain field undoes and redoes what the user typed in it, in the
//! window's one order with the app's edits ("Undo Typing", design 2.1
//! §3.3); a password field and a number field keep no history, and keep
//! Undo, and beep, while what the user typed in them is the window's newest
//! change. During a composition a field keeps both and changes nothing, and
//! the menu greys them. Otherwise the app's edits answer through it.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Command, ImeReplace, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    TextEntry, TextInput, Utf16Range,
};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::numeric::Fixed;
use kui_core::phase::{
    Action, ActionCx, Config, Lease, LensAtMut, Marks, Phases, StateId, TextConfig,
};
use kui_core::undo::{Outcome, UndoEdit};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::edit::Edit;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_types::{CommandIndex, MenuText};
use kui_widgets::{
    Component, FieldSource, FieldState, FieldValue, NumField, NumFieldState, TextField, Theme, Ui,
};

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct Form {
        note: FieldState,
        search: FieldState,
        name: FieldState,
        password: FieldState,
        amount: NumFieldState,
        entry: NumFieldState,
        title: FieldState,
        /// Another state the search field is bound to while `rebound`.
        alias: FieldState,
        /// Another state the password field is bound to while `rebound`.
        secret_alias: FieldState,
        rebound: Local<bool>,
        /// The password field shows its text (it is no password field).
        shown: Local<bool>,
        enabled: Local<bool>,
        /// The app pushes no undo edit for what a field tells it.
        forgets: Local<bool>,
        /// The password field tells the app of its changes.
        heard: Local<bool>,
        /// What the app's edits' undo (`-name`) and redo (`+name`) did.
        log: Local<Vec<String>>,
    }
}

/// An app edit that logs its runs.
struct Act {
    form: StateId<Form>,
    name: &'static str,
}

impl Act {
    fn log(&self, cx: &mut Lease<'_>, sign: char) -> Outcome {
        cx.update(self.form, |form, marks| {
            form.log
                .edit(marks, |log| log.push(format!("{sign}{}", self.name)));
        })
        .map_or(Outcome::Gone, |()| Outcome::Done)
    }
}

/// The app records what a field told it as the edit `name`, unless it
/// forgets to.
fn record(form: StateId<Form>, state: &mut Form, marks: &mut Marks, name: &'static str) {
    if !*state.forgets.current() {
        marks.undo_push(Act { form, name });
    }
}

impl UndoEdit for Act {
    fn name(&self) -> MenuText {
        MenuText::new(self.name)
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.log(cx, '-')
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.log(cx, '+')
    }
}

/// An app's edit for a change of the title's text: a run of typing merges
/// into one.
struct Write(Act);

impl UndoEdit for Write {
    fn name(&self) -> MenuText {
        self.0.name()
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.undo(cx)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.redo(cx)
    }

    fn merge(&mut self, _: Self) -> Result<(), Self> {
        Ok(())
    }
}

/// The app keeps an undo of the title's typing itself.
fn retitled(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |_, marks| {
        let name = "Title";
        marks.undo_push(Write(Act { form, name }));
    });
}

/// Enter in the note adds it and empties the field, which keeps the focus.
fn add_note(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |state, marks| {
        let _ = state.note.clear(marks);
        record(form, state, marks, "Add");
    });
}

/// Enter in the search leaves its text.
fn search(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |state, marks| record(form, state, marks, "Search"));
}

fn rename(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |state, marks| record(form, state, marks, "Rename"));
}

fn set_password(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), (): ()) {
    cx.update(form, |state, marks| record(form, state, marks, "Password"));
}

fn set_amount(cx: &mut ActionCx<'_>, form: StateId<Form>, (): (), _: Fixed) {
    cx.update(form, |state, marks| record(form, state, marks, "Amount"));
}

#[derive(PartialEq)]
struct FormScreen {
    form: StateId<Form>,
    style: StyleId,
}

impl Component for FormScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let (form, style) = (self.form, self.style);
        let enabled = *ui.read(&ui.state(form).enabled);
        let heard = *ui.read(&ui.state(form).heard);
        let shown = *ui.read(&ui.state(form).shown);
        ui.column().gap(8.0).show(|ui| {
            ui.add(
                TextField::of(Form::note(form), style)
                    .enabled(enabled)
                    .on_submit(Action::new(form, (), add_note)),
            );
            let search_state = if *ui.read(&ui.state(form).rebound) {
                Form::alias(form)
            } else {
                Form::search(form)
            };
            ui.add(TextField::of(search_state, style).on_submit(Action::new(form, (), search)));
            ui.add(
                TextField::of(Form::name(form), style)
                    .entry(true)
                    .on_submit(Action::new(form, (), rename)),
            );
            let password_state = if *ui.read(&ui.state(form).rebound) {
                Form::secret_alias(form)
            } else {
                Form::password(form)
            };
            ui.add(
                TextField::of(password_state, style)
                    .secure(!shown)
                    .on_change(heard.then(|| Action::new(form, (), set_password)))
                    .on_submit(Action::new(form, (), set_password)),
            );
            ui.add(
                NumField::of(Form::amount(form), style)
                    .stepper(true)
                    .clamp(Fixed::new(0, 0), Fixed::new(LIMIT, 0))
                    .enabled(enabled)
                    .on_commit(Action::new(form, (), set_amount)),
            );
            ui.add(
                NumField::of(Form::entry(form), style)
                    .entry(true)
                    .on_commit(Action::new(form, (), set_amount)),
            );
            ui.add(
                TextField::of(Form::title(form), style).on_change(Action::new(form, (), retitled)),
            );
        });
    }
}

/// The form's fields, in tree order.
const NOTE: usize = 0;
const SEARCH: usize = 1;
const NAME: usize = 2;
const PASSWORD: usize = 3;
const AMOUNT: usize = 4;
const ENTRY: usize = 5;
const FIELDS: usize = 6;
/// The most the amount's field takes.
const LIMIT: i64 = 1_000_000;
/// The last field, whose typing the app records itself.
const TITLE: usize = FIELDS;

/// The search field's other state ([`Form::alias`]), in [`Rig::texts`].
const ALIAS: usize = FIELDS + 1;

/// The password field's other state ([`Form::secret_alias`]), after it.
const SECRET_ALIAS: usize = FIELDS + 2;

/// The fields that keep an edit history: the plain text fields.
const PLAIN: [usize; 4] = [NOTE, SEARCH, NAME, TITLE];

/// What one press of Undo or Redo did.
#[derive(Debug, PartialEq, Eq)]
enum Did {
    /// The app's edits that ran, and no beep.
    Ran(Vec<String>),
    /// Nothing but a beep.
    Beeped,
    /// The focused field undid or redid its own typing: every field's text
    /// after it.
    Edited(Vec<String>),
    /// Nothing at all.
    Nothing,
}

fn ran(edits: &[&str]) -> Did {
    Did::Ran(edits.iter().map(|&edit| edit.to_owned()).collect())
}

struct Rig {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    form: StateId<Form>,
    fields: Vec<NodeId>,
    /// The Edit menu's Undo and Redo as last composed: the name each
    /// offers, or `None` while greyed.
    menu: [Option<String>; 2],
    /// The host's last text input number.
    seq: u64,
    /// The focused field's count of changes the host did not send, as it
    /// last showed the host.
    foreign: u32,
}

fn now() -> Stamp {
    Stamp::at(Instant::now())
}

/// The window's end-of-iteration compose of the Edit menu into `menu`: the
/// name Undo and Redo each offer, or `None` while greyed.
fn compose(phases: &mut Phases, menu: &mut [Option<String>; 2]) {
    phases.compose_edit_menu();
    if let Some((enabled, changed)) = phases.take_menu_titles() {
        let mut names = [None, None];
        for (entry, text, _) in changed {
            names[usize::from(entry == CommandIndex::REDO_TITLE)] = Some(text);
        }
        for (at, name) in names.into_iter().enumerate() {
            if enabled & (1 << at) == 0 {
                menu[at] = None;
            } else if let Some(name) = name {
                menu[at] = Some(name.as_str().to_owned());
            }
        }
    }
}

impl Rig {
    fn new() -> Self {
        let mut declared = DeclaredStyles::new();
        let line = TextStyle::default().font_size(14.0).max_lines(1);
        let style = declared.declare(&line.overflow(TextOverflow::Visible));
        let cfg = Config::default().with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let (themes, form) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let form = lease.insert_state(|cx| Form {
                note: FieldState::new(cx),
                search: FieldState::new(cx),
                name: FieldState::with_text(cx, "kettle"),
                password: FieldState::with_text(cx, "ab"),
                amount: NumFieldState::new(cx, Fixed::new(100, 0)),
                entry: NumFieldState::new(cx, Fixed::new(100, 0)),
                title: FieldState::new(cx),
                alias: FieldState::with_text(cx, "other"),
                secret_alias: FieldState::with_text(cx, "cd"),
                rebound: cx.local(false),
                shown: cx.local(false),
                enabled: cx.local(true),
                forgets: cx.local(false),
                heard: cx.local(false),
                log: cx.local(Vec::new()),
            });
            (themes, form)
        };
        let phases = unrooted.root(themes.root(FormScreen { form, style }));
        let mut rig = Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            form,
            fields: Vec::new(),
            menu: [None, None],
            seq: 0,
            foreign: 0,
        };
        rig.frame(true);
        let mut stack = vec![rig.phases.root()];
        while let Some(node) = stack.pop() {
            let nodes = rig.phases.nodes();
            let flags = nodes.node(node).expect("mounted").flags();
            let kids: Vec<_> = nodes.children(node).expect("mounted").iter().collect();
            if flags.contains(NodeFlags::FOCUSABLE) {
                rig.fields.push(node);
            }
            stack.extend(kids.into_iter().rev());
        }
        assert_eq!(rig.fields.len(), FIELDS + 1);
        rig
    }

    /// A frame, then the window's end-of-iteration compose of the menu.
    fn frame(&mut self, full: bool) {
        self.delta.reset();
        let _ = self.phases.frame(full, &mut self.delta);
        compose(&mut self.phases, &mut self.menu);
    }

    fn send(&mut self, inputs: &[Input]) {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame(false);
    }

    fn focus(&mut self, field: Option<usize>) {
        let to = field.map(|field| self.fields[field]);
        self.phases.lease().focus(to);
        self.send(&[]);
        assert_eq!(self.phases.focused(), to);
    }

    /// A rig whose app has pushed `Old`, with `field` focused.
    fn at(field: usize) -> Self {
        let mut rig = Self::new();
        rig.push("Old");
        rig.focus(Some(field));
        rig
    }

    /// Change the app's own state, with `f`.
    fn app(&mut self, f: impl FnOnce(&mut Form, &mut Marks)) {
        self.change(f);
        self.frame(false);
    }

    /// Change the app's own state with `f`, and end the window's iteration
    /// before a frame runs: the menu is composed, nothing painted.
    fn change(&mut self, f: impl FnOnce(&mut Form, &mut Marks)) {
        let form = self.form;
        self.phases.lease().update(form, f).expect("the form");
        compose(&mut self.phases, &mut self.menu);
    }

    fn push(&mut self, name: &'static str) {
        let form = self.form;
        self.phases.lease().undo_push(Act { form, name });
        self.frame(false);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers, text: &str) {
        let input = Input::Key {
            key,
            code: None,
            pressed: true,
            repeat: false,
            modifiers,
            text: self.pending.text(text),
            command: None,
            stamp: now(),
        };
        self.send(&[input]);
    }

    fn tap(&mut self, key: NamedKey) {
        self.key(Key::Named(key), Modifiers::NONE, "");
    }

    fn type_char(&mut self, c: char) {
        self.key(
            Key::Character(c),
            Modifiers::NONE,
            c.encode_utf8(&mut [0; 4]),
        );
    }

    fn command(&mut self, command: Command, text: &str, repeat: bool) {
        let input = Input::Command {
            command,
            text: self.pending.text(text),
            seen: self.phases.clipboard_writes(),
            repeat,
            stamp: now(),
        };
        self.send(&[input]);
    }

    fn click(&mut self, at: Point) {
        let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
        let stamp = now();
        self.send(&[
            Input::Down {
                button,
                at,
                modifiers,
                stamp,
            },
            Input::Up {
                button,
                at,
                modifiers,
                stamp: Stamp::at(stamp.os + Duration::from_millis(20)),
            },
        ]);
    }

    /// `input` from the host's text system.
    fn text(&mut self, input: TextInput) {
        self.seq += 1;
        let entry = TextEntry::fresh(self.seq);
        self.send(&[Input::Text {
            input,
            entry,
            stamp: now(),
        }]);
    }

    /// A composition step: `text` marked, the caret after it.
    fn mark(&mut self, text: &str) {
        self.mark_over(text, None);
    }

    /// [`Self::mark`] in place of `replace`'s text, when it names any: a
    /// range of the text the field last showed the host.
    fn mark_over(&mut self, text: &str, replace: Option<Utf16Range>) {
        if let Some(shown) = self.phases.take_ime() {
            self.foreign = shown.foreign;
        }
        let foreign = self.foreign;
        let text = self.pending.text(text);
        self.text(TextInput::Mark {
            text,
            selected: Utf16Range::empty(u32::MAX),
            replace: replace.map(|range| ImeReplace { range, foreign }),
        });
    }

    /// Every field's text, the composition's range in the password's with
    /// it, and the other state of each field the form rebinds: a state left
    /// out would read as [`Did::Nothing`] when its field undoes typing in
    /// it. The password field's other state is easy to miss, as only a
    /// rebound field that shows its text undoes there: one that hides it
    /// keeps no history.
    fn texts(&mut self) -> (Vec<String>, Option<std::ops::Range<usize>>) {
        let lease = self.phases.lease();
        let form = lease.state(self.form).expect("the form");
        let text = |field: &FieldState| field.text(&lease).to_owned();
        let number = |field: &NumFieldState| field.text(&lease).to_owned();
        (
            vec![
                text(&form.note),
                text(&form.search),
                text(&form.name),
                text(&form.password),
                number(&form.amount),
                number(&form.entry),
                text(&form.title),
                text(&form.alias),
                text(&form.secret_alias),
            ],
            form.password.get(&lease).buffer().marked(),
        )
    }

    /// One press (or a held chord's repeat) of Undo or Redo: an app's edit
    /// ran, it beeped, nothing happened (none of these changes a field's
    /// text), or the focused field undid or redid its own typing (only its
    /// text changed).
    fn press(&mut self, command: Command, repeat: bool) -> Did {
        let texts = self.texts();
        self.phases.take_beep();
        self.command(command, "", repeat);
        let after = self.texts();
        let log = self
            .phases
            .lease()
            .update(self.form, |form, marks| {
                form.log.edit(marks, std::mem::take)
            })
            .expect("the form");
        match (log.is_empty(), self.phases.take_beep(), after != texts) {
            // An app's edit may write a field's text (`Retext`).
            (false, false, _) => Did::Ran(log),
            (true, true, false) => Did::Beeped,
            (true, false, false) => Did::Nothing,
            (true, false, true) => Did::Edited(after.0),
            did => panic!("{command:?}: ran {log:?}, beeped and edited: {did:?}"),
        }
    }

    /// Undo or Redo (`command`) at the focused plain field `field`: it
    /// answers itself, and its text becomes `to`.
    #[track_caller]
    fn field_does(&mut self, command: Command, field: usize, to: &str, why: &str) {
        match self.press(command, false) {
            Did::Edited(texts) => assert_eq!(texts[field], to, "{why}"),
            did => panic!("{why}: {command:?} did {did:?}, not the field's"),
        }
    }

    /// What the user did in the focused field `field` is its to answer
    /// for: a plain field undoes it (its text changes) and redoes it (back
    /// to the text as it is now); a password or number field keeps Undo and
    /// beeps ([`Self::keeps`]).
    #[track_caller]
    fn answers(&mut self, field: usize, why: &str) {
        if !PLAIN.contains(&field) {
            self.keeps(why);
            return;
        }
        let now = self.texts().0[field].clone();
        assert_eq!(self.names()[0], Some("Typing"), "{why}");
        let Did::Edited(undone) = self.undo() else {
            panic!("{why}: Undo was not the field's");
        };
        assert_ne!(undone[field], now, "{why}: undone");
        assert_eq!(self.names()[1], Some("Typing"), "{why}");
        self.field_does(Command::Redo, field, &now, why);
        assert_eq!(self.names()[0], Some("Typing"), "{why}");
    }

    fn undo(&mut self) -> Did {
        self.press(Command::Undo, false)
    }

    fn redo(&mut self) -> Did {
        self.press(Command::Redo, false)
    }

    /// The menu's Undo and Redo names.
    fn names(&self) -> [Option<&str>; 2] {
        [self.menu[0].as_deref(), self.menu[1].as_deref()]
    }

    /// The focused field keeps Undo: a press beeps, a repeat is silent, and
    /// the menu names the typing.
    #[track_caller]
    fn keeps(&mut self, why: &str) {
        assert_eq!(self.names(), [Some("Typing"), None], "{why}");
        assert_eq!(self.undo(), Did::Beeped, "{why}");
        assert_eq!(self.press(Command::Undo, true), Did::Nothing, "{why}");
        assert_eq!(self.redo(), Did::Beeped, "{why}");
        assert_eq!(self.press(Command::Redo, true), Did::Nothing, "{why}");
        assert_eq!(self.names(), [Some("Typing"), None], "{why}");
    }

    /// Undo and Redo run the app's newest edit, `name`, as the menu says.
    #[track_caller]
    fn passes(&mut self, name: &str, why: &str) {
        assert_eq!(self.names(), [Some(name), None], "{why}");
        assert_eq!(self.undo(), ran(&[&format!("-{name}")]), "{why}");
        assert_eq!(self.names()[1], Some(name), "{why}");
        assert_eq!(self.redo(), ran(&[&format!("+{name}")]), "{why}");
        assert_eq!(self.names(), [Some(name), None], "{why}");
    }
}

/// A field whose text is as it was when it took the focus passes Undo and
/// Redo on to the app's edits, after a caret move, a selection and a copy
/// too. Once the user types, the typing answers them: a plain field undoes
/// and redoes it, and a password or number field keeps them and beeps, so
/// an Undo meant for the typing never reverses the app's last edit behind
/// it, until the field loses the focus.
#[test]
fn a_field_keeps_undo_only_for_what_was_typed() {
    for field in 0..FIELDS {
        let mut rig = Rig::at(field);
        rig.passes("Old", "untouched");
        rig.tap(NamedKey::ArrowLeft);
        rig.command(Command::SelectAll, "", false);
        rig.command(Command::Copy, "", false);
        rig.passes("Old", "a selection and a copy");
        rig.type_char('7');
        rig.answers(field, "a typed digit");
        rig.type_char('8');
        rig.answers(field, "another");
        rig.focus(None);
        rig.passes("Old", "blurred");
        rig.focus(Some(field));
        rig.passes("Old", "focused again");
    }
}

/// Every way a user edits the text counts: a delete, a cut and a paste.
/// One that changes nothing (a delete with nothing to delete, a refused
/// paste) does not.
#[test]
fn deletes_cuts_and_pastes_are_typing() {
    for field in [NOTE, PASSWORD, AMOUNT] {
        let mut rig = Rig::at(field);
        rig.command(Command::SelectAll, "", false);
        rig.tap(NamedKey::Backspace);
        // The note is empty from the start.
        if field == NOTE {
            rig.passes("Old", "nothing to delete");
        } else {
            rig.answers(field, "a delete");
        }
        let mut rig = Rig::at(field);
        rig.command(Command::Paste, "", false);
        rig.passes("Old", "nothing to paste");
        rig.command(Command::Paste, "42", false);
        rig.answers(field, "a paste");
    }
    for field in [NAME, AMOUNT] {
        let mut rig = Rig::at(field);
        rig.command(Command::SelectAll, "", false);
        rig.command(Command::Cut, "", false);
        rig.answers(field, "a cut");
    }
}

/// The newest change answers first, at a field that keeps no history. An
/// app's edit made after the typing is undone through the field, then the
/// typing is the newer one again; and typing after it is newer, and voids
/// what it could redo.
#[test]
fn typing_and_the_apps_edits_answer_newest_first() {
    for field in [PASSWORD, AMOUNT, ENTRY] {
        let mut rig = Rig::at(field);
        rig.type_char('1');
        rig.push("New");
        rig.passes("New", "pushed after the typing");
        assert_eq!(rig.undo(), ran(&["-New"]));
        assert_eq!(rig.names(), [Some("Typing"), Some("New")]);
        assert_eq!(rig.undo(), Did::Beeped, "the typing is the newer one");
        assert_eq!(rig.redo(), ran(&["+New"]), "a kept Undo voids nothing");
        rig.type_char('2');
        rig.keeps("typed after the edit");
        rig.push("Newer");
        assert_eq!(rig.undo(), ran(&["-Newer"]));
        rig.type_char('3');
        rig.keeps("typed after its undo, which it voids");
        rig.focus(None);
        rig.passes("New", "the app's own order holds");
    }
}

/// An open composition keeps Undo and Redo, with no beep, and stays: no
/// app's edit is reversed behind it. Its steps are no typing: cancelled, it
/// leaves the field as it was, and Undo passes again. Committed, by the
/// input method or by a click, it is typing; so is one begun in place of
/// other text, which no cancel brings back.
#[test]
fn a_composition_keeps_undo() {
    let mut rig = Rig::at(PASSWORD);
    rig.tap(NamedKey::End);
    let composing = |rig: &mut Rig, why: &str| {
        let marked = rig.texts().1;
        assert!(marked.is_some(), "{why}: composing");
        assert_eq!(rig.names(), [None, None], "{why}: both greyed");
        for command in [Command::Undo, Command::Redo] {
            assert_eq!(rig.press(command, false), Did::Nothing, "{why}");
            assert_eq!(rig.press(command, true), Did::Nothing, "{why}");
        }
    };
    rig.mark("\u{b4}");
    rig.mark("\u{a8}");
    composing(&mut rig, "untouched before it");
    rig.mark("");
    assert_eq!(rig.texts().1, None);
    rig.passes("Old", "cancelled");

    rig.mark("\u{b4}");
    let text = rig.pending.text("\u{e9}");
    rig.text(TextInput::Insert {
        text,
        typed: None,
        replace: None,
    });
    rig.keeps("committed");
    rig.mark("\u{b4}");
    composing(&mut rig, "typed before it");

    let mut rig = Rig::at(PASSWORD);
    rig.tap(NamedKey::End);
    rig.mark("\u{b4}");
    let [x, y, _, h] = rig.phases.rect(rig.fields[PASSWORD]).expect("laid out");
    rig.click(Point::new(x + 4.0, y + 0.5 * h));
    assert_eq!(rig.texts().1, None);
    assert_eq!(rig.texts().0[PASSWORD], "ab\u{b4}");
    rig.keeps("committed by a click");

    let mut rig = Rig::at(PASSWORD);
    rig.command(Command::SelectAll, "", false);
    rig.mark("\u{b4}");
    composing(&mut rig, "over a selection");
    rig.mark("");
    assert_eq!(rig.texts().0[PASSWORD], "");
    rig.keeps("its selected text is gone");

    let mut rig = Rig::at(PASSWORD);
    rig.tap(NamedKey::End);
    rig.mark_over("\u{b4}", Some(Utf16Range::new(0, 1)));
    composing(&mut rig, "in place of the first letter");
    rig.mark("");
    assert_eq!(rig.texts().0[PASSWORD], "b");
    rig.keeps("the letter is gone");
}

/// An app that records a submit or a number field's commit has what was
/// typed, and the field keeps the focus: Undo reaches every edit of the
/// app's then, one after another.
#[test]
fn typing_the_app_took_is_the_apps() {
    let mut rig = Rig::at(NOTE);
    for _ in 0..2 {
        rig.type_char('m');
        rig.tap(NamedKey::Enter);
        assert_eq!(rig.texts().0[NOTE], "");
    }
    assert_eq!(rig.phases.focused(), Some(rig.fields[NOTE]));
    assert_eq!(rig.undo(), ran(&["-Add"]));
    assert_eq!(rig.undo(), ran(&["-Add"]), "not stopped by the typing");
    assert_eq!(rig.undo(), ran(&["-Old"]), "the edit before both");

    let mut rig = Rig::at(SEARCH);
    rig.type_char('m');
    rig.tap(NamedKey::Enter);
    assert_eq!(rig.texts().0[SEARCH], "m");
    rig.passes("Search", "recorded, though the text stays");
    assert_eq!(rig.undo(), ran(&["-Search"]));
    assert_eq!(rig.undo(), ran(&["-Old"]), "the edit before it");

    let mut rig = Rig::at(AMOUNT);
    for _ in 0..2 {
        rig.type_char('7');
        rig.keeps("a draft");
        rig.tap(NamedKey::Enter);
    }
    assert_eq!(rig.undo(), ran(&["-Amount"]));
    assert_eq!(rig.undo(), ran(&["-Amount"]));
    rig.tap(NamedKey::ArrowUp);
    rig.passes("Amount", "a step commits");
    rig.type_char('7');
    rig.tap(NamedKey::ArrowUp);
    rig.passes("Amount", "a step commits the draft");
    assert_eq!(rig.undo(), ran(&["-Amount"]));
    assert_eq!(rig.undo(), ran(&["-Amount"]), "the step before it");

    for field in [NAME, ENTRY] {
        let mut rig = Rig::at(field);
        rig.type_char('7');
        rig.tap(NamedKey::Enter);
        assert_eq!(rig.phases.focused(), None);
        let name = if field == NAME { "Rename" } else { "Amount" };
        rig.passes(name, "committed, and left");
    }
}

/// An app that records the typing itself, an edit its `on_change` pushes,
/// answers for it: the field claims nothing, and the run of typing still
/// merges into one of the app's edits.
#[test]
fn typing_the_app_records_is_the_apps() {
    for _ in 0..20 {
        let mut rig = Rig::at(TITLE);
        let started = Instant::now();
        for c in "abc".chars() {
            rig.type_char(c);
        }
        // The hub merges changes at most a second apart.
        if started.elapsed() > Duration::from_millis(900) {
            continue;
        }
        rig.passes("Title", "typed");
        assert_eq!(rig.undo(), ran(&["-Title"]), "one edit for the run");
        assert_eq!(rig.undo(), ran(&["-Old"]), "nothing left of the field's");
        return;
    }
    panic!("three keys took over 0.9 s, 20 times");
}

/// So does one that records a composition's steps: committed as it stands,
/// by the input method or by a click, it changes no text, and the app's
/// edit of its last step is still the newest. One the app forgot, or was
/// not told of (a field that tells only its submits), is the field's.
#[test]
fn a_composition_the_app_recorded_is_the_apps() {
    for (heard, forgets) in [(true, false), (true, true), (false, false)] {
        for click in [false, true] {
            let mut rig = Rig::at(PASSWORD);
            rig.app(|form, marks| {
                form.heard.set(marks, heard);
                form.forgets.set(marks, forgets);
            });
            rig.tap(NamedKey::End);
            if !heard {
                rig.type_char('x');
                rig.tap(NamedKey::Enter);
                rig.passes("Password", "a recorded submit");
            }
            rig.mark("\u{b4}");
            if click {
                let [x, y, _, h] = rig.phases.rect(rig.fields[PASSWORD]).expect("laid out");
                rig.click(Point::new(x + 4.0, y + 0.5 * h));
            } else {
                rig.text(TextInput::Unmark);
            }
            let (texts, marked) = rig.texts();
            assert!(texts[PASSWORD].ends_with('\u{b4}') && marked.is_none());
            if heard && !forgets {
                rig.passes("Password", "recorded");
            } else {
                rig.keeps("not recorded");
            }
        }
    }
}

/// An app that records no undo for a submit, a commit or a step leaves what
/// was typed to the field: an Undo meant for it does not reverse the edit
/// the app made before.
#[test]
fn what_the_app_does_not_record_stays_the_fields() {
    let at = |field| {
        let mut rig = Rig::at(field);
        rig.app(|form, marks| {
            form.forgets.set(marks, true);
        });
        rig
    };
    for field in [NOTE, SEARCH, AMOUNT] {
        let mut rig = at(field);
        rig.tap(NamedKey::Enter);
        rig.passes("Old", "nothing typed");
        rig.type_char('7');
        rig.tap(NamedKey::Enter);
        assert_eq!(rig.phases.focused(), Some(rig.fields[field]));
        if field == NOTE {
            // The app emptied the note: the program's write ends the
            // field's history (design 2.1 D19).
            rig.passes("Old", "emptied by the app");
        } else {
            rig.answers(field, "submitted or committed");
        }
        rig.focus(None);
        rig.passes("Old", "blurred");
    }
    let mut rig = at(AMOUNT);
    rig.tap(NamedKey::ArrowUp);
    rig.keeps("a step");
    let mut rig = at(AMOUNT);
    rig.command(Command::SelectAll, "", false);
    rig.type_char('-');
    rig.tap(NamedKey::Enter);
    assert_eq!(rig.texts().0[AMOUNT], "-", "no number");
    rig.keeps("a refused commit");
}

/// A number field's step at its limit commits nothing and changes no value.
/// Typing the app did not record stays the field's; a draft that is no
/// number, which the step throws away, leaves nothing typed.
#[test]
fn a_step_at_the_limit_is_no_edit() {
    let mut rig = Rig::at(AMOUNT);
    rig.tap(NamedKey::ArrowUp);
    rig.passes("Amount", "the control: off the limit it is one");

    let mut rig = Rig::at(AMOUNT);
    rig.app(|form, marks| {
        form.forgets.set(marks, true);
    });
    rig.command(Command::SelectAll, "", false);
    rig.command(Command::Paste, &LIMIT.to_string(), false);
    rig.tap(NamedKey::Enter);
    rig.focus(None);
    rig.focus(Some(AMOUNT));
    rig.tap(NamedKey::ArrowUp);
    rig.passes("Old", "no step");
    rig.command(Command::SelectAll, "", false);
    rig.type_char('-');
    rig.keeps("a draft");
    rig.tap(NamedKey::ArrowUp);
    assert_eq!(rig.texts().0[AMOUNT], LIMIT.to_string(), "thrown away");
    rig.passes("Old", "nothing typed is left");
    rig.command(Command::SelectAll, "", false);
    rig.command(Command::Paste, &LIMIT.to_string(), false);
    rig.tap(NamedKey::Enter);
    rig.keeps("committed, not recorded");
    rig.tap(NamedKey::ArrowUp);
    rig.keeps("no step after it");
}

/// A press on a number field's stepper takes the focus from a field with
/// typing in it: the step is the newest change, as the app's edit or, when
/// the app records none, as the number field's own.
#[test]
fn a_stepper_press_leaves_the_typing_behind() {
    for forgets in [false, true] {
        let mut rig = Rig::at(NOTE);
        rig.app(|form, marks| {
            form.forgets.set(marks, forgets);
        });
        rig.type_char('m');
        let [x, y, w, h] = rig.phases.rect(rig.fields[AMOUNT]).expect("laid out");
        let before = rig.texts().0;
        rig.click(Point::new(x + w - 14.0, y + 0.5 * h));
        assert_ne!(rig.texts().0[AMOUNT], before[AMOUNT], "stepped");
        assert_eq!(rig.phases.focused(), Some(rig.fields[AMOUNT]));
        if forgets {
            rig.keeps("the number field's step");
        } else {
            rig.passes("Amount", "the app's edit");
            assert_eq!(rig.undo(), ran(&["-Amount"]));
            assert_eq!(rig.undo(), ran(&["-Old"]), "not the note's typing");
        }
    }
}

/// Escape brings the app's text back, so nothing typed is left. A number
/// field's step in entry mode is typing, until it is back at the app's
/// value.
#[test]
fn a_reverted_draft_is_no_typing() {
    for field in [NAME, ENTRY] {
        let mut rig = Rig::at(field);
        let before = rig.texts();
        rig.type_char('7');
        rig.tap(NamedKey::Escape);
        assert_eq!(rig.texts(), before);
        rig.passes("Old", "escaped");
    }
    let mut rig = Rig::at(AMOUNT);
    rig.type_char('7');
    rig.tap(NamedKey::Escape);
    assert_eq!(rig.phases.focused(), Some(rig.fields[AMOUNT]));
    rig.passes("Old", "reverted, and still focused");

    let mut rig = Rig::at(ENTRY);
    rig.tap(NamedKey::ArrowUp);
    rig.keeps("a step");
    rig.tap(NamedKey::ArrowDown);
    rig.passes("Old", "and back");
}

/// A field disabled while it has the focus keeps it, and the typing: Undo
/// does what the menu still names.
#[test]
fn a_disabled_field_answers_as_the_menu_says() {
    for field in [NOTE, AMOUNT] {
        let mut rig = Rig::at(field);
        rig.type_char('7');
        rig.app(|form, marks| {
            form.enabled.set(marks, false);
        });
        assert_eq!(rig.phases.focused(), Some(rig.fields[field]));
        rig.keeps("disabled");
    }
    // Its value changed with nothing told to it, and no Paint since: the
    // menu still names the typing, so the key beeps, then names the app's.
    let mut rig = Rig::at(NOTE);
    rig.type_char('7');
    rig.app(|form, marks| {
        form.enabled.set(marks, false);
    });
    rig.change(|form, marks| {
        form.note.value.edit(marks, |value| {
            let _ = value.set_text("zz");
        });
    });
    assert_eq!(rig.names(), [Some("Typing"), None], "unseen");
    assert_eq!(rig.undo(), Did::Beeped, "the menu named the typing");
    rig.passes("Old", "after the beep");
}

/// An app's edit that writes the search field's text, as an app's undo of
/// its own change to a field does.
struct Retext {
    form: StateId<Form>,
    from: &'static str,
    to: &'static str,
}

impl Retext {
    fn write(&self, cx: &mut Lease<'_>, sign: char, text: &str) -> Outcome {
        cx.update(self.form, |form, marks| {
            let _ = form.search.set_text(marks, text);
            form.log
                .edit(marks, |log| log.push(format!("{sign}Retext")));
        })
        .map_or(Outcome::Gone, |()| Outcome::Done)
    }
}

impl UndoEdit for Retext {
    fn name(&self) -> MenuText {
        MenuText::new("Retext")
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.write(cx, '-', self.from)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.write(cx, '+', self.to)
    }
}

/// Window check 8 (design 2.1 §8.3), headless: typing, an app's edit made
/// while the field keeps the focus, then more typing. Three Undos take back
/// the second typing, the app's edit and the first typing; three Redos
/// bring them back; after each the Edit menu names the tier that answers
/// next. Typing never voids its own report.
#[test]
fn typing_an_apps_edit_and_more_typing_undo_in_turn() {
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.type_char('b');
    assert_eq!(rig.names(), [Some("Typing"), None], "the typing's own");
    rig.push("New");
    assert_eq!(rig.phases.focused(), Some(rig.fields[SEARCH]));
    assert_eq!(rig.names(), [Some("New"), None]);
    rig.type_char('c');
    rig.type_char('d');
    assert_eq!(rig.names(), [Some("Typing"), None]);

    rig.field_does(Command::Undo, SEARCH, "ab", "the second typing");
    assert_eq!(rig.names(), [Some("New"), Some("Typing")]);
    assert_eq!(rig.undo(), ran(&["-New"]));
    assert_eq!(rig.names(), [Some("Typing"), Some("New")]);
    rig.field_does(Command::Undo, SEARCH, "", "the first typing");
    assert_eq!(rig.names(), [Some("Old"), Some("Typing")]);

    rig.field_does(Command::Redo, SEARCH, "ab", "the first typing again");
    assert_eq!(rig.names(), [Some("Typing"), Some("New")]);
    assert_eq!(rig.redo(), ran(&["+New"]));
    assert_eq!(rig.names(), [Some("New"), Some("Typing")]);
    rig.field_does(Command::Redo, SEARCH, "abcd", "the second typing again");
    assert_eq!(rig.names(), [Some("Typing"), None]);
}

/// The program's writes end a plain field's history (design 2.1 D19):
/// `set_text`, `clear` and an `edit` that changes the text, on the focused
/// field. After each the Edit menu stops naming the typing with no key, and
/// Undo reaches the app's edit behind it: the field never splices into the
/// text the program wrote. An `edit` that changes no text ends nothing.
#[test]
fn a_program_write_ends_the_fields_history() {
    type Write = fn(&mut Form, &mut Marks);
    let writes: [(&str, Write, &str); 4] = [
        (
            "set_text",
            |form, marks| {
                let _ = form.search.set_text(marks, "zz");
            },
            "zz",
        ),
        (
            "clear",
            |form, marks| {
                let _ = form.search.clear(marks);
            },
            "",
        ),
        (
            "edit",
            |form, marks| {
                form.search.edit(marks, |value| {
                    let _ = value.set_text("edited");
                });
            },
            "edited",
        ),
        (
            "another value",
            |form, marks| {
                form.search
                    .edit(marks, |value| *value = FieldValue::with_text("new"));
            },
            "new",
        ),
    ];
    for (name, write, text) in writes {
        let mut rig = Rig::at(SEARCH);
        rig.type_char('a');
        rig.type_char('b');
        assert_eq!(rig.names(), [Some("Typing"), None], "{name}");
        rig.change(write);
        assert_eq!(rig.names(), [Some("Old"), None], "{name}: before a frame");
        rig.frame(false);
        assert_eq!(rig.texts().0[SEARCH], text, "{name}");
        assert_eq!(rig.names(), [Some("Old"), None], "{name}: with no key");
        rig.passes("Old", name);
        assert_eq!(rig.texts().0[SEARCH], text, "{name}: never spliced");
        rig.type_char('c');
        rig.answers(SEARCH, name);
    }
    // A write that keeps the typed bytes where the history put them: only
    // the count of edits tells the history the text changed.
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.type_char('b');
    rig.app(|form, marks| {
        let _ = form.search.set_text(marks, "abzz");
    });
    rig.passes("Old", "the typed bytes kept");
    assert_eq!(rig.texts().0[SEARCH], "abzz", "never spliced");
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.app(|form, marks| {
        form.search.edit(marks, |value| {
            let _ = value.apply(Edit::SelectAll);
        });
    });
    rig.answers(SEARCH, "a selection is no write");
}

/// Swap the search field's state with its alias as an app does: a swap
/// marks nothing by itself (kui-core's states say so), so it marks both
/// values, and the next frame paints what each field shows now.
fn swap_search(form: &mut Form, marks: &mut Marks) {
    std::mem::swap(&mut form.search, &mut form.alias);
    form.search.value.edit(marks, |_| ());
    form.alias.value.edit(marks, |_| ());
}

/// Another value under the focused field, with a count of edits equal to
/// the one its history saw (two states swapped, as a row moves under an
/// index lens): the history is dropped, not spliced into the other text.
/// A swap that marks both values paints the field, which reads the other
/// value, so the Edit menu stops naming the typing with no key. A bare
/// swap marks nothing: the menu still names the typing, as the screen
/// still shows it, so the key beeps, and the app's edit answers the next.
#[test]
fn another_value_under_the_field_ends_its_history() {
    for marked in [true, false] {
        let mut rig = Rig::at(SEARCH);
        rig.app(|form, marks| {
            let _ = form.alias.set_text(marks, "q");
            let _ = form.alias.set_text(marks, "abzz");
        });
        rig.type_char('a');
        rig.type_char('b');
        assert_eq!(rig.names(), [Some("Typing"), None]);
        if marked {
            rig.app(swap_search);
        } else {
            rig.app(|form, _| std::mem::swap(&mut form.search, &mut form.alias));
            assert_eq!(rig.names(), [Some("Typing"), None], "nothing marked");
            assert_eq!(rig.undo(), Did::Beeped, "the menu named the typing");
        }
        assert_eq!(rig.texts().0[SEARCH], "abzz");
        assert_eq!(rig.names(), [Some("Old"), None], "marked: {marked}");
        assert_eq!(rig.undo(), ran(&["-Old"]), "the app's, not the field's");
        assert_eq!(rig.texts().0[SEARCH], "abzz", "never spliced");
    }
}

/// The app writes the focused field's value cell itself
/// (`FieldState::value`, not `set_text`), so nothing tells the field: its
/// Paint, which reads the value, finds the value's mark moved, drops the
/// history, and the Edit menu names the app's edit with no key. A key that
/// lands before that Paint, while the menu still names the typing, beeps
/// rather than run the app's edit the menu did not name.
#[test]
fn a_write_nothing_tells_the_field_of_ends_its_history() {
    let write = |form: &mut Form, marks: &mut Marks| {
        form.search.value.edit(marks, |value| {
            let _ = value.set_text("zz");
        });
    };
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    assert_eq!(rig.names(), [Some("Typing"), None]);
    rig.app(write);
    assert_eq!(rig.names(), [Some("Old"), None], "with no key");
    rig.passes("Old", "written through the cell");
    assert_eq!(rig.texts().0[SEARCH], "zz");

    for command in [Command::Undo, Command::Redo] {
        let mut rig = Rig::at(SEARCH);
        rig.type_char('a');
        if command == Command::Redo {
            assert!(matches!(rig.undo(), Did::Edited(_)));
            assert_eq!(rig.names(), [Some("Old"), Some("Typing")]);
        }
        rig.change(write);
        assert_eq!(
            rig.press(command, false),
            Did::Beeped,
            "{command:?}: the menu named the typing"
        );
        assert_eq!(
            rig.names(),
            [Some("Old"), None],
            "{command:?}: then the app's"
        );
        assert_eq!(rig.texts().0[SEARCH], "zz", "{command:?}: never spliced");
        rig.passes("Old", "after the beep");
    }
}

/// A clone of a field's value is another value: put under the field (a
/// draft written back, a duplicated row), it ends the field's history,
/// though its count of edits and its text are those the history saw,
/// rather than undo typing it never held.
#[test]
fn a_cloned_value_is_another_value() {
    let mut rig = Rig::at(SEARCH);
    rig.app(|form, marks| {
        let copy = form.search.value.current().clone();
        form.alias.value.set(marks, copy);
    });
    rig.type_char('x');
    rig.app(|form, marks| {
        form.alias.value.edit(marks, |value| {
            let _ = value.set_text("x");
        });
    });
    rig.app(swap_search);
    assert_eq!(rig.texts().0[SEARCH], "x");
    assert_eq!(rig.names(), [Some("Old"), None], "another value");
    assert_eq!(rig.undo(), ran(&["-Old"]), "the app's, not the field's");
    assert_eq!(rig.texts().0[SEARCH], "x", "the typing is not this value's");
}

/// A program that takes the value out and puts the same one back wrote the
/// field all the same: the history ends, as the Edit menu says, though the
/// text and the value are the ones it saw.
#[test]
fn a_value_taken_and_put_back_ends_the_history() {
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    assert_eq!(rig.names(), [Some("Typing"), None]);
    rig.app(|form, marks| {
        let taken = form.search.edit(marks, std::mem::take);
        form.search.edit(marks, |value| *value = taken);
    });
    assert_eq!(rig.names(), [Some("Old"), None]);
    rig.passes("Old", "put back");
    assert_eq!(rig.texts().0[SEARCH], "a");
    rig.type_char('b');
    rig.answers(SEARCH, "typed after it");
}

/// A password shown while a composition is open in it: the click or the
/// Select All that ends the composition gives the Edit menu its titles
/// back.
#[test]
fn a_composition_open_as_the_password_is_shown_ends_with_the_menu() {
    for select_all in [false, true] {
        let mut rig = Rig::at(PASSWORD);
        rig.tap(NamedKey::End);
        rig.mark("\u{b4}");
        assert_eq!(rig.names(), [None, None], "composing");
        rig.app(|form, marks| {
            form.shown.set(marks, true);
        });
        if select_all {
            rig.command(Command::SelectAll, "", false);
        } else {
            let [x, y, _, h] = rig.phases.rect(rig.fields[PASSWORD]).expect("laid out");
            rig.click(Point::new(x + 4.0, y + 0.5 * h));
        }
        assert_eq!(rig.texts().1, None, "ended: select all {select_all}");
        assert_eq!(
            rig.names(),
            [Some("Old"), None],
            "no longer greyed: select all {select_all}"
        );
        rig.passes("Old", "after the composition");
    }
}

/// A key that changes no text (an arrow key, Select All) lands in the field
/// after a change nothing told it of, before its Paint, or after a bare
/// swap, which no Paint follows: the field finds the value changed there,
/// so the Edit menu stops naming the typing at that key, and the next Undo
/// is the app's edit it names.
#[test]
fn a_caret_key_reports_a_change_nothing_told_the_field_of() {
    type Change = fn(&mut Form, &mut Marks);
    let changes: [(&str, Change); 3] = [
        ("a write to the cell", |form, marks| {
            form.search.value.edit(marks, |value| {
                let _ = value.set_text("other");
            });
        }),
        ("a marked swap", swap_search),
        ("a bare swap", |form, _| {
            std::mem::swap(&mut form.search, &mut form.alias);
        }),
    ];
    for (name, change) in changes {
        for select_all in [false, true] {
            let mut rig = Rig::at(SEARCH);
            rig.type_char('a');
            rig.type_char('b');
            rig.change(change);
            assert_eq!(rig.names(), [Some("Typing"), None], "{name}: unseen");
            if select_all {
                rig.command(Command::SelectAll, "", false);
            } else {
                rig.tap(NamedKey::ArrowLeft);
            }
            let why = format!("{name}, select all: {select_all}");
            assert_eq!(rig.names(), [Some("Old"), None], "{why}");
            rig.passes("Old", &why);
            assert_eq!(rig.texts().0[SEARCH], "other", "{why}: never spliced");
        }
    }
}

/// The app writes the text as the field tells it, and records nothing
/// (an `on_submit` that empties the note, its app forgetting the undo):
/// the write ends the field's history all the same.
#[test]
fn a_write_the_app_does_not_record_ends_the_history() {
    let mut rig = Rig::at(NOTE);
    rig.app(|form, marks| {
        form.forgets.set(marks, true);
    });
    rig.type_char('m');
    rig.tap(NamedKey::Enter);
    assert_eq!(rig.texts().0[NOTE], "");
    rig.passes("Old", "emptied, unrecorded");
    assert_eq!(rig.texts().0[NOTE], "", "never spliced");
}

/// A password field the program writes keeps its rule: the Edit menu
/// still names the typing, and the key beeps, as before the write.
#[test]
fn a_program_write_to_a_password_field_keeps_its_rule() {
    let mut rig = Rig::at(PASSWORD);
    rig.type_char('7');
    rig.keeps("typed");
    rig.app(|form, marks| {
        let _ = form.password.clear(marks);
    });
    rig.keeps("cleared by the app");
    rig.type_char('8');
    rig.keeps("typed again");
}

/// A program's write ends a password field's composition, and with it the
/// greyed Edit menu: the next key names the typing again.
#[test]
fn a_program_write_ends_a_password_fields_composition() {
    let mut rig = Rig::at(PASSWORD);
    rig.tap(NamedKey::End);
    rig.mark("\u{b4}");
    assert_eq!(rig.names(), [None, None], "composing");
    rig.app(|form, marks| {
        let _ = form.password.set_text(marks, "xy");
    });
    assert_eq!(rig.texts().1, None, "the write ended it");
    rig.type_char('1');
    rig.keeps("typed after the write");
}

/// An entry field's Escape puts its text back as one change that takes no
/// stamp: it voids no redo list of the app's.
#[test]
fn a_restore_voids_no_redo() {
    let mut rig = Rig::at(NAME);
    assert_eq!(rig.undo(), ran(&["-Old"]));
    rig.app(|form, marks| {
        let _ = form.name.set_text(marks, "x");
    });
    rig.tap(NamedKey::Escape);
    assert_eq!(rig.texts().0[NAME], "kettle", "put back");
    assert_eq!(rig.names()[1], Some("Old"), "the redo stays");
    assert_eq!(rig.redo(), ran(&["+Old"]));
}

/// A paste and a run of deletes are groups of their own: Undo takes back
/// the paste, then the typing before it; the deletes, then the typing.
#[test]
fn a_paste_and_deletes_undo_apart_from_the_typing() {
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.type_char('b');
    rig.command(Command::Paste, "cd", false);
    assert_eq!(rig.texts().0[SEARCH], "abcd");
    rig.field_does(Command::Undo, SEARCH, "ab", "the paste");
    rig.field_does(Command::Undo, SEARCH, "", "the typing");

    let mut rig = Rig::at(SEARCH);
    for c in "abc".chars() {
        rig.type_char(c);
    }
    rig.tap(NamedKey::Backspace);
    rig.tap(NamedKey::Backspace);
    assert_eq!(rig.texts().0[SEARCH], "a");
    rig.field_does(Command::Undo, SEARCH, "abc", "both deletes");
    rig.field_does(Command::Undo, SEARCH, "", "the typing");
}

/// A caret the pointer moves closes the typing's group, as an arrow key's
/// does: typing after it is a group of its own.
#[test]
fn a_click_closes_the_typing_group() {
    let mut rig = Rig::at(SEARCH);
    for c in "abc".chars() {
        rig.type_char(c);
    }
    let [x, y, w, h] = rig.phases.rect(rig.fields[SEARCH]).expect("laid out");
    rig.click(Point::new(x + 4.0, y + 0.5 * h));
    rig.click(Point::new(x + w - 4.0, y + 0.5 * h));
    rig.type_char('d');
    assert_eq!(rig.texts().0[SEARCH], "abcd");
    rig.field_does(Command::Undo, SEARCH, "abc", "the typing after the clicks");
    rig.field_does(Command::Undo, SEARCH, "", "the typing before them");
}

/// A password field that shows its text keeps Undo for what was typed
/// while it was hidden, which it cannot undo, as the password field did;
/// typing after it is undone; hidden again, it keeps Undo for the typing
/// it held. The Edit menu names the typing throughout.
#[test]
fn a_field_that_shows_or_hides_its_text_keeps_undo_for_its_typing() {
    let mut rig = Rig::at(PASSWORD);
    rig.tap(NamedKey::End);
    rig.type_char('7');
    rig.keeps("typed while hidden");
    rig.app(|form, marks| {
        form.shown.set(marks, true);
    });
    assert_eq!(rig.phases.focused(), Some(rig.fields[PASSWORD]));
    rig.keeps("shown");
    rig.type_char('8');
    assert_eq!(rig.texts().0[PASSWORD], "ab78");
    rig.field_does(Command::Undo, PASSWORD, "ab7", "typed while shown");
    assert_eq!(rig.names(), [Some("Typing"), Some("Typing")]);
    assert_eq!(rig.undo(), Did::Beeped, "the typing it cannot undo");
    rig.field_does(Command::Redo, PASSWORD, "ab78", "and back");
    rig.app(|form, marks| {
        form.shown.set(marks, false);
    });
    rig.keeps("hidden again");
    rig.focus(None);
    rig.passes("Old", "blurred");

    // Undoing all typing in a shown field leaves only a redo; hiding it
    // drops that redo and clears "Redo Typing" from the Edit menu.
    let mut rig = Rig::new();
    rig.push("Old");
    rig.app(|form, marks| {
        form.shown.set(marks, true);
    });
    rig.focus(Some(PASSWORD));
    rig.tap(NamedKey::End);
    rig.type_char('8');
    rig.field_does(Command::Undo, PASSWORD, "ab", "undone before hiding");
    assert_eq!(rig.names(), [Some("Old"), Some("Typing")]);
    rig.app(|form, marks| {
        form.shown.set(marks, false);
    });
    assert_eq!(rig.redo(), Did::Beeped, "redo dropped on hide");
    assert_eq!(rig.texts().0[PASSWORD], "ab");
    assert_eq!(
        rig.names(),
        [Some("Old"), None],
        "stale Redo Typing cleared on hide"
    );
    assert_eq!(rig.undo(), ran(&["-Old"]), "Undo matches the menu");
    assert_eq!(rig.redo(), ran(&["+Old"]), "Redo matches the menu");
}

/// A field that hides its text drops its history in the frame that lays it
/// out, with no event reaching it (a show-password button leaves the field
/// focused and sends it nothing): what was typed while it showed its text
/// leaves the history's storage at once, and the Edit menu stops naming a
/// redo the field no longer holds, while it keeps Undo for the typing it
/// still holds (D21).
#[test]
fn a_field_that_hides_its_text_drops_its_history_with_no_event() {
    let mut rig = Rig::new();
    rig.push("Old");
    rig.app(|form, marks| {
        form.shown.set(marks, true);
    });
    rig.focus(Some(PASSWORD));
    rig.tap(NamedKey::End);
    rig.type_char('8');
    rig.tap(NamedKey::ArrowLeft);
    rig.tap(NamedKey::ArrowRight);
    rig.type_char('9');
    rig.field_does(Command::Undo, PASSWORD, "ab8", "the second run");
    assert_eq!(rig.names(), [Some("Typing"), Some("Typing")]);
    rig.app(|form, marks| {
        form.shown.set(marks, false);
    });
    assert_eq!(
        rig.names(),
        [Some("Typing"), None],
        "hidden: Undo kept for the first run, the redo dropped"
    );
    rig.keeps("hidden with no event");

    // Undone to the end and hidden, then shown again, with no event in
    // between: the history held before the field hid its text is gone, so
    // Redo has nothing of the field's left.
    let mut rig = Rig::new();
    rig.push("Old");
    rig.app(|form, marks| {
        form.shown.set(marks, true);
    });
    rig.focus(Some(PASSWORD));
    rig.tap(NamedKey::End);
    rig.type_char('8');
    rig.field_does(Command::Undo, PASSWORD, "ab", "undone while shown");
    assert_eq!(rig.names(), [Some("Old"), Some("Typing")]);
    rig.app(|form, marks| {
        form.shown.set(marks, false);
    });
    assert_eq!(rig.names(), [Some("Old"), None], "hidden: no Redo Typing");
    rig.app(|form, marks| {
        form.shown.set(marks, true);
    });
    assert_eq!(rig.names(), [Some("Old"), None], "shown: nothing to redo");
    assert_eq!(rig.redo(), Did::Beeped, "the undone typing stays undone");
    assert_eq!(rig.texts().0[PASSWORD], "ab");
    rig.passes("Old", "shown again");
}

/// An app's undo that writes the field's text back is the program's write:
/// the field's history ends, and the next Undo is the app's edit before it.
#[test]
fn an_apps_undo_that_writes_the_text_back_ends_the_history() {
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.type_char('b');
    let form = rig.form;
    rig.app(|state, marks| {
        let _ = state.search.set_text(marks, "xyz");
        marks.undo_push(Retext {
            form,
            from: "ab",
            to: "xyz",
        });
    });
    assert_eq!(rig.names(), [Some("Retext"), None]);
    assert_eq!(rig.undo(), ran(&["-Retext"]));
    assert_eq!(rig.texts().0[SEARCH], "ab");
    assert_eq!(rig.names(), [Some("Old"), Some("Retext")], "no typing left");
    assert_eq!(rig.undo(), ran(&["-Old"]));
    assert_eq!(rig.texts().0[SEARCH], "ab", "never spliced");
}

/// Bound to another state, the field drops its history, and the Edit menu
/// stops naming the old state's typing with no key; typing into the new
/// state is the field's again.
#[test]
fn a_rebind_ends_the_fields_history() {
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.answers(SEARCH, "typed");
    rig.app(|form, marks| {
        form.rebound.set(marks, true);
    });
    assert_eq!(
        rig.phases.focused(),
        Some(rig.fields[SEARCH]),
        "the same field"
    );
    assert_eq!(rig.names(), [Some("Old"), None], "with no key");
    rig.passes("Old", "rebound");
    assert_eq!(rig.texts().0[ALIAS], "other");
    rig.type_char('z');
    assert_eq!(rig.texts().0[ALIAS], "otherz");
    assert_eq!(rig.texts().0[SEARCH], "a", "the old state keeps its text");
    rig.app(|form, marks| {
        let _ = form.search.set_text(marks, "written");
    });
    assert_eq!(
        rig.names(),
        [Some("Typing"), None],
        "a write to the old state is not the field's"
    );
    rig.field_does(Command::Undo, ALIAS, "other", "the new state's typing");
    rig.field_does(Command::Redo, ALIAS, "otherz", "and back");

    // Rebinding a focused password field drops its typing too, so Cmd-Z
    // runs the app's edit the menu named instead of beeping.
    let mut rig = Rig::at(PASSWORD);
    rig.tap(NamedKey::End);
    rig.type_char('7');
    rig.keeps("typed into password");
    rig.app(|form, marks| {
        form.rebound.set(marks, true);
    });
    assert_eq!(
        rig.phases.focused(),
        Some(rig.fields[PASSWORD]),
        "the same password field"
    );
    assert_eq!(rig.names(), [Some("Old"), None], "with no key");
    rig.passes("Old", "password field rebound");
    rig.type_char('9');
    rig.keeps("typed into rebound password");
}

/// A program's write to a field without the focus takes no stamp: the
/// hub's redo list stays.
#[test]
fn a_write_to_a_field_without_the_focus_voids_no_redo() {
    let mut rig = Rig::at(NOTE);
    assert_eq!(rig.undo(), ran(&["-Old"]));
    assert_eq!(rig.names(), [None, Some("Old")]);
    rig.app(|form, marks| {
        let _ = form.search.set_text(marks, "zz");
    });
    assert_eq!(rig.names(), [None, Some("Old")], "nothing new");
    assert_eq!(rig.redo(), ran(&["+Old"]));
}

/// A key that changes no text (a Backspace in an empty field) takes no
/// stamp: the app's redo list stays.
#[test]
fn a_no_op_backspace_voids_no_redo() {
    let mut rig = Rig::new();
    rig.push("Categorize");
    rig.focus(Some(NOTE));
    assert_eq!(rig.undo(), ran(&["-Categorize"]));
    rig.tap(NamedKey::Backspace);
    assert_eq!(rig.names(), [None, Some("Categorize")]);
    assert_eq!(rig.redo(), ran(&["+Categorize"]));
}

/// The field's redo list holds only while the window's epoch does: an
/// app's new change after the field's undo voids it, and Redo then has
/// nothing to do.
#[test]
fn a_new_change_voids_the_fields_redo() {
    let mut rig = Rig::at(SEARCH);
    rig.type_char('a');
    rig.field_does(Command::Undo, SEARCH, "", "undone");
    assert_eq!(rig.names(), [Some("Old"), Some("Typing")]);
    rig.push("New");
    assert_eq!(rig.names(), [Some("New"), None], "the field's redo is void");
    assert_eq!(rig.redo(), Did::Beeped);
    rig.passes("New", "the app's change");
    assert_eq!(rig.texts().0[SEARCH], "");
}

/// A single-line field's history ends with its editing: a blur drops it,
/// and the field passes Undo on when it takes the focus again.
#[test]
fn a_blur_ends_the_fields_history() {
    for field in [NOTE, SEARCH] {
        let mut rig = Rig::at(field);
        rig.type_char('a');
        rig.focus(None);
        assert_eq!(rig.names(), [Some("Old"), None]);
        rig.focus(Some(field));
        rig.passes("Old", "focused again");
        assert_eq!(rig.texts().0[field], "a");
    }
}

/// A small pseudo-random sequence (xorshift), the same on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) % sides
    }
}

/// What the property test knows besides the menu: when a beep is right for
/// typing the menu names, and which texts an Undo may bring back.
#[derive(Default)]
struct Known {
    /// A change of the program's may be unseen: the focused field has
    /// painted nothing since. The key may beep, once.
    unseen: bool,
    /// The search states were swapped bare: until the field paints for
    /// another reason, a write to its value paints nothing either.
    blind: bool,
    /// The password field had the focus while it hid its text, so once it
    /// shows it, it may hold typing it keeps Undo for and cannot undo.
    carried: bool,
    /// The texts each state has shown since its field's history began, in
    /// [`Rig::texts`]' order: an Undo or a Redo brings back one of them, so
    /// a group spliced into another text reads as wrong.
    shown: Vec<HashSet<String>>,
}

impl Known {
    /// Every state's text now, among those it has shown.
    fn note(&mut self, rig: &mut Rig) {
        let texts = rig.texts().0;
        self.shown.resize_with(texts.len(), HashSet::new);
        for (shown, text) in self.shown.iter_mut().zip(texts) {
            shown.insert(text);
        }
    }

    /// The histories over `states` end: only their texts now count.
    fn end(&mut self, rig: &mut Rig, states: &[usize]) {
        for &state in states {
            if let Some(shown) = self.shown.get_mut(state) {
                shown.clear();
            }
        }
        self.note(rig);
    }
}

/// The property test's walk: a window, the dice, what is known of it, and
/// its controls.
struct Walk {
    dice: Dice,
    rig: Rig,
    known: Known,
    /// The form's two flags: the search and password fields are bound to
    /// their other states, and the password field shows its text.
    rebound: bool,
    shown: bool,
    /// How often the menu named the typing, an app's edit, and nothing.
    named: [u32; 3],
    /// How often a field undid or redid its typing, and how often the
    /// password field did, showing its text.
    edited: u32,
    edited_password: u32,
    /// How often a field may have refused for a change it had not seen.
    refused: u32,
    /// How often a program's change landed on the focused search field
    /// while the menu named its typing.
    landed: u32,
}

impl Walk {
    fn new() -> Self {
        let mut walk = Self {
            dice: Dice(0x9e37_79b9_7f4a_7c15),
            rig: Rig::new(),
            known: Known::default(),
            rebound: false,
            shown: false,
            named: [0; 3],
            edited: 0,
            edited_password: 0,
            refused: 0,
            landed: 0,
        };
        walk.known.note(&mut walk.rig);
        walk
    }

    fn at(&self, field: usize) -> bool {
        self.rig.phases.focused() == Some(self.rig.fields[field])
    }

    /// One roll of the dice: what the user, the app or the program does.
    fn step(&mut self, step: u32) {
        let focus = self.rig.phases.focused();
        let at_search = self.at(SEARCH);
        // Right after a write no frame has painted, half the time a caret
        // key or an Undo: what the field must answer before its Paint.
        let kind = if self.known.unseen && self.dice.roll(2) == 0 {
            [7, 9, 23, 24][self.dice.roll(4) as usize]
        } else {
            self.dice.roll(28)
        };
        // Whether a frame follows a program's change, or the next step.
        let mut framed = true;
        let rig = &mut self.rig;
        match kind {
            0..=3 => rig.type_char(char::from(b'0' + self.dice.roll(10) as u8)),
            4 => rig.tap(NamedKey::Backspace),
            5 => rig.tap(NamedKey::Enter),
            6 => rig.tap(NamedKey::Escape),
            7 => rig.tap(NamedKey::ArrowUp),
            8 => rig.command(Command::Cut, "", false),
            9 => rig.command(Command::SelectAll, "", false),
            10 => rig.push(["Move", "Sort", "Merge"][self.dice.roll(3) as usize]),
            11 => rig.focus(None),
            12 => {
                let forgets = self.dice.roll(2) == 0;
                rig.app(|form, marks| {
                    form.forgets.set(marks, forgets);
                });
            }
            13 => rig.focus(Some(self.dice.roll(FIELDS as u64 + 1) as usize)),
            // The fields that rebind, and that the program writes, more often.
            14 => rig.focus(Some([SEARCH, PASSWORD][self.dice.roll(2) as usize])),
            kind @ (15..=17 | 21 | 22) => {
                self.write(kind);
                framed = self.dice.roll(3) != 0;
            }
            18 => {
                self.rebound = !self.rebound;
                let rebound = self.rebound;
                rig.app(|form, marks| {
                    form.rebound.set(marks, rebound);
                });
                let states = [SEARCH, ALIAS, PASSWORD, SECRET_ALIAS];
                self.known.end(rig, &states);
                (self.known.blind, self.known.carried) = (false, false);
            }
            19 => {
                self.shown = !self.shown;
                let shown = self.shown;
                rig.app(|form, marks| {
                    form.shown.set(marks, shown);
                });
                self.known.end(rig, &[PASSWORD, SECRET_ALIAS]);
            }
            20 => {
                if let Some(focus) = focus {
                    let [x, y, w, h] = rig.phases.rect(focus).expect("laid out");
                    let along = self.dice.roll(5) as f32 / 4.0;
                    rig.click(Point::new(x + 4.0 + (w - 8.0) * along, y + 0.5 * h));
                }
            }
            23 => rig.tap(NamedKey::ArrowLeft),
            _ => {
                for _ in 0..self.dice.roll(4) {
                    self.press(step);
                }
            }
        }
        if self.rig.phases.focused() != focus {
            // A blur ends a field's history, and a field that takes the
            // focus paints.
            self.known.blind &= !(at_search || self.at(SEARCH));
            (self.known.unseen, self.known.carried) = (false, false);
            self.known.shown.clear();
        }
        if framed {
            self.rig.frame(false);
        }
        self.known.unseen = !framed || self.known.blind;
        self.known.carried |= !self.shown && self.at(PASSWORD);
        self.known.note(&mut self.rig);
    }

    /// A program's change of `kind` under the search field (or, for 15,
    /// the note or the title), with no frame yet.
    fn write(&mut self, kind: u64) {
        let (mut state, mut swapped) = (SEARCH, false);
        let rig = &mut self.rig;
        let typing = rig.names()[0] == Some("Typing");
        match kind {
            15 => {
                state = [NOTE, SEARCH, TITLE][self.dice.roll(3) as usize];
                rig.change(|form, marks| {
                    let field = match state {
                        NOTE => &mut form.note,
                        SEARCH => &mut form.search,
                        _ => &mut form.title,
                    };
                    let _ = field.set_text(marks, "w");
                });
            }
            16 => rig.change(|form, marks| {
                form.search.value.edit(marks, |value| {
                    let _ = value.set_text("r");
                });
            }),
            17 => {
                rig.change(swap_search);
                (swapped, self.known.blind) = (true, false);
            }
            21 => {
                rig.change(|form, _| std::mem::swap(&mut form.search, &mut form.alias));
                (swapped, self.known.blind) = (true, true);
            }
            _ => rig.change(|form, marks| {
                form.search
                    .edit(marks, |value| *value = FieldValue::with_text("n"));
            }),
        }
        // A write reaches the state it names, whether or not the field is
        // bound to it now: the other state's history goes on.
        let states: &[usize] = if swapped { &[SEARCH, ALIAS] } else { &[state] };
        self.known.end(rig, states);
        let under = state == SEARCH && (swapped || !self.rebound);
        self.landed += u32::from(typing && under && self.at(SEARCH));
    }

    /// One press of Undo or Redo does what the menu's title names.
    fn press(&mut self, step: u32) {
        let redo = self.dice.roll(3) == 0;
        let (command, sign) = if redo {
            (Command::Redo, '+')
        } else {
            (Command::Undo, '-')
        };
        let name = self.rig.menu[usize::from(redo)].clone();
        // The state of the focused field, where it keeps a history.
        let state = PLAIN
            .into_iter()
            .chain(self.shown.then_some(PASSWORD))
            .find(|&field| self.at(field))
            .map(|field| match field {
                SEARCH if self.rebound => ALIAS,
                PASSWORD if self.rebound => SECRET_ALIAS,
                field => field,
            });
        let before = self.rig.texts().0;
        let did = self.rig.press(command, false);
        let undid = |state: usize| match &did {
            Did::Edited(after) => after.iter().enumerate().all(|(at, text)| {
                if at == state {
                    self.known.shown[state].contains(text)
                } else {
                    *text == before[at]
                }
            }),
            _ => false,
        };
        let (kind, did_it) = match (name.as_deref(), state) {
            (Some("Typing"), Some(state)) if undid(state) => {
                self.edited += 1;
                self.edited_password += u32::from(self.at(PASSWORD));
                (0, true)
            }
            (Some("Typing"), Some(_)) => {
                self.refused += u32::from(self.known.unseen);
                let beeps = self.known.unseen || self.known.carried;
                (0, beeps && did == Did::Beeped)
            }
            (Some("Typing"), None) => (0, did == Did::Beeped),
            (Some(name), _) => (1, did == Did::Ran(vec![format!("{sign}{name}")])),
            (None, _) => (2, did == Did::Beeped),
        };
        assert!(
            did_it,
            "step {step}: {command:?} named {name:?} did {did:?} (from {before:?})"
        );
        self.named[kind] += 1;
        self.known.unseen = false;
    }
}

/// After any sequence of keys and clicks in a field, focus moves, submits
/// the app records or forgets, edits of the app's own, the program's
/// writes (told to the field, written to its value cell behind it, or
/// another value in its place), two states swapped under a field, marked
/// or bare, rebinds, and a password field shown and hidden, each program's
/// write followed by a frame or by the next key at once, Undo and Redo do
/// what the menu's titles name. For the app's edit, that edit. For
/// "Typing", the field's own undo or redo, which changes its state alone,
/// to a text it has shown since its history began. A beep, for a greyed
/// item; for typing a field that keeps no history holds; and at a plain
/// field only where a change may be unseen, or for typing it holds from
/// while it was hidden.
#[test]
fn the_key_does_what_the_menu_names() {
    let mut walk = Walk::new();
    for step in 0..30_000 {
        walk.step(step);
    }
    // The controls: the walk met each case it is for.
    let Walk { named, edited, .. } = walk;
    let (password, refused, landed) = (walk.edited_password, walk.refused, walk.landed);
    let met = format!(
        "named {named:?}, {edited} undone or redone, {password} at a shown password, \
         {refused} refused, {landed} changes under a field's typing"
    );
    assert!(named.iter().all(|&n| n >= 500), "{met}");
    assert!(edited >= 500 && password >= 20, "{met}");
    assert!(refused >= 10 && landed >= 100, "{met}");
}

kui_core::state! {
    struct Rows {
        /// One field's state a row, in the rows' order.
        rows: Box<[FieldState]>,
        /// The rows' ids, in the same order: a row's field is keyed by it.
        ids: Local<Vec<u64>>,
    }
}

#[inline(never)]
fn row(rows: &Rows, at: u32) -> &FieldState {
    &rows.rows[at as usize]
}

#[inline(never)]
fn row_mut(rows: &mut Rows, at: u32) -> &mut FieldState {
    &mut rows.rows[at as usize]
}

/// A field a row, keyed by the row's id, each bound to its row through an
/// index lens.
#[derive(PartialEq)]
struct RowsScreen {
    rows: StateId<Rows>,
    style: StyleId,
}

impl Component for RowsScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let (rows, style) = (self.rows, self.style);
        let ids = ui.read(&ui.state(rows).ids).clone();
        ui.column().gap(8.0).show(|ui| {
            for (at, id) in (0..).zip(ids) {
                ui.keyed(id, |ui| {
                    ui.add(TextField::of(LensAtMut::new(rows, row, row_mut, at), style));
                });
            }
        });
    }
}

/// A row deleted above another moves the other's field, kept by its key,
/// to a new index: a rebind. The field writes nothing through the index it
/// left, which no longer holds a row once the last row moved up (an index
/// lens on a store that shrinks): the frame lays the field out over the
/// row it shows now.
#[test]
fn a_field_over_an_index_lens_writes_nothing_through_the_index_it_left() {
    let mut declared = DeclaredStyles::new();
    let line = TextStyle::default().font_size(14.0).max_lines(1);
    let style = declared.declare(&line.overflow(TextOverflow::Visible));
    let cfg = Config::default().with_text(TextConfig::new(library(), declared));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let (themes, rows) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let rows = lease.insert_state(|cx| Rows {
            rows: Box::new([
                FieldState::with_text(cx, "first"),
                FieldState::with_text(cx, "second"),
            ]),
            ids: cx.local(vec![1, 2]),
        });
        (themes, rows)
    };
    let mut phases = unrooted.root(themes.root(RowsScreen { rows, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    let _ = phases.frame(true, &mut delta);
    phases
        .lease()
        .update(rows, |rows, marks| {
            let mut kept = std::mem::take(&mut rows.rows).into_vec();
            kept.remove(0);
            rows.rows = kept.into_boxed_slice();
            rows.ids.edit(marks, |ids| {
                ids.remove(0);
            });
        })
        .expect("the rows");
    delta.reset();
    let _ = phases.frame(false, &mut delta);
    let lease = phases.lease();
    let state = lease.state(rows).expect("the rows");
    assert_eq!(state.rows.len(), 1);
    assert_eq!(state.rows[0].text(&lease), "second");
}

/// A window of one field, with its Edit menu.
struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    menu: [Option<String>; 2],
    field: NodeId,
}

impl Window {
    /// The window of what `make` makes, its one field focused.
    fn new<C: Component>(make: impl FnOnce(&mut Lease<'_>, StyleId) -> C) -> Self {
        let mut declared = DeclaredStyles::new();
        let line = TextStyle::default().font_size(14.0).max_lines(1);
        let style = declared.declare(&line.overflow(TextOverflow::Visible));
        let cfg = Config::default().with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let (themes, screen) = {
            let mut lease = unrooted.lease();
            (THEME.install(&mut lease), make(&mut lease, style))
        };
        let mut phases = unrooted.root(themes.root(screen));
        let mut delta = FrameDelta::with_capacity(CAP);
        let _ = phases.frame(true, &mut delta);
        let mut nodes = vec![phases.root()];
        let field = loop {
            let node = nodes.pop().expect("a field that takes the focus");
            let table = phases.nodes();
            let flags = table.node(node).expect("mounted").flags();
            if flags.contains(NodeFlags::FOCUSABLE) {
                break node;
            }
            nodes.extend(table.children(node).expect("mounted").iter());
        };
        let mut window = Self {
            phases,
            delta,
            pending: Pending::new(),
            menu: [None, None],
            field,
        };
        window.focus(Some(field));
        window
    }

    /// The inputs waiting, a frame, and the menu's compose.
    fn turn(&mut self) {
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.delta.reset();
        let _ = self.phases.frame(false, &mut self.delta);
        compose(&mut self.phases, &mut self.menu);
    }

    fn focus(&mut self, to: Option<NodeId>) {
        self.phases.lease().focus(to);
        self.turn();
        assert_eq!(self.phases.focused(), to);
    }

    fn key(&mut self, key: Key, text: &str) {
        let input = Input::Key {
            key,
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: self.pending.text(text),
            command: None,
            stamp: now(),
        };
        self.pending.push(input);
        self.turn();
    }

    fn undo(&mut self) {
        let input = Input::Command {
            command: Command::Undo,
            text: self.pending.text(""),
            seen: self.phases.clipboard_writes(),
            repeat: false,
            stamp: now(),
        };
        self.pending.push(input);
        self.turn();
    }
}

/// One text field, bound through `source`.
#[derive(PartialEq)]
struct One<S: FieldSource> {
    source: S,
    style: StyleId,
}

impl<S: FieldSource> Component for One<S> {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(TextField::of(self.source, self.style));
    }
}

/// Type "a" into the one field of a window, bound through the source that
/// `source` makes, change the program's state with `change`, which tells
/// the field nothing, and run a frame: the menu's names before and after
/// the change, then the field's text once Undo was pressed.
fn typed_then<S: FieldSource>(
    source: impl FnOnce(&mut Lease<'_>) -> S,
    change: impl FnOnce(&mut Lease<'_>, S),
) -> ([[Option<String>; 2]; 2], String) {
    let mut bound = None;
    let mut window = Window::new(|lease, style| {
        let source = source(lease);
        bound = Some(source);
        One { source, style }
    });
    let source = bound.expect("made with the window");
    window.key(Key::Character('a'), "a");
    let typed = window.menu.clone();
    change(&mut window.phases.lease(), source);
    window.turn();
    let changed = window.menu.clone();
    window.undo();
    let lease = window.phases.lease();
    let text = source
        .get(&lease)
        .expect("the field")
        .text(&lease)
        .to_owned();
    ([typed, changed], text)
}

/// Two rows; a [`Detail`] shows the first.
fn two_rows(lease: &mut Lease<'_>) -> StateId<Rows> {
    lease.insert_state(|cx| Rows {
        rows: Box::new([
            FieldState::with_text(cx, "first"),
            FieldState::with_text(cx, "second"),
        ]),
        ids: cx.local(vec![0]),
    })
}

/// An entry field over the row the first of [`Rows::ids`] names.
#[derive(PartialEq)]
struct Detail {
    rows: StateId<Rows>,
    style: StyleId,
}

impl Component for Detail {
    fn view(&self, ui: &mut Ui<'_>) {
        let rows = self.rows;
        let at = ui.read(&ui.state(rows).ids)[0] as u32;
        let source = LensAtMut::new(rows, row, row_mut, at);
        ui.add(TextField::of(source, self.style).entry(true));
    }
}

/// An entry field bound to another row while it has the focus forgets the
/// text it took from the first, which Escape and a blur put back: neither
/// writes it over the row it shows now.
#[test]
fn an_entry_field_bound_to_another_state_never_writes_the_old_text_there() {
    for escape in [false, true] {
        let mut shown = None;
        let mut window = Window::new(|lease, style| {
            let rows = two_rows(lease);
            shown = Some(rows);
            Detail { rows, style }
        });
        let rows = shown.expect("made with the window");
        window
            .phases
            .lease()
            .update(rows, |rows, marks| {
                rows.ids.edit(marks, |ids| ids[0] = 1);
            })
            .expect("the rows");
        window.turn();
        assert_eq!(
            window.phases.focused(),
            Some(window.field),
            "the same field"
        );
        if escape {
            window.key(Key::Named(NamedKey::Escape), "");
        }
        window.focus(None);
        let lease = window.phases.lease();
        let state = lease.state(rows).expect("the rows");
        let texts = [0, 1].map(|at: usize| state.rows[at].text(&lease).to_owned());
        assert_eq!(texts, ["first", "second"], "escape: {escape}");
    }
}

/// A field bound through its own state, or through an index lens, reports
/// from its Paint as one bound through a form's lens does: a write to its
/// value's cell, and two rows swapped under an index lens (both marked),
/// end the history and the menu's "Undo Typing" with no key, and Undo then
/// changes no text.
#[test]
fn every_source_reports_a_change_nothing_told_the_field_of() {
    fn write<S: FieldSource>(lease: &mut Lease<'_>, source: S) {
        source
            .update(lease, |field, marks| {
                field.value.edit(marks, |value| {
                    let _ = value.set_text("zz");
                });
            })
            .expect("the field");
    }
    fn rows(lease: &mut Lease<'_>) -> LensAtMut<Rows, FieldState> {
        LensAtMut::new(two_rows(lease), row, row_mut, 1)
    }
    let cases = [
        (
            "its own state",
            typed_then(|lease| lease.insert_state(FieldState::new), write),
            "zz",
        ),
        ("an index lens", typed_then(rows, write), "zz"),
        (
            "rows swapped",
            typed_then(rows, |lease, at| {
                lease
                    .update(at.state(), |rows, marks| {
                        rows.rows.swap(0, 1);
                        for row in &mut rows.rows {
                            row.value.edit(marks, |_| ());
                        }
                    })
                    .expect("the rows");
            }),
            "first",
        ),
    ];
    for (name, ([typed, changed], text), want) in cases {
        assert_eq!(typed, [Some("Typing".to_owned()), None], "{name}: typed");
        assert_eq!(changed, [None, None], "{name}: with no key");
        assert_eq!(text, want, "{name}: never spliced");
    }
}
