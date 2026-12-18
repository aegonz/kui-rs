//! A plain text field inside an open sheet keeps its own edit history
//! (design 2.1 §3.3, F-951's addendum): Undo and Redo in it take back and
//! bring back what was typed there, and its typing, a change inside the
//! modal pop-up, leaves the app's redo list behind the sheet alone
//! (F-922).

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{Command, Input, Key, Modifiers, Pending, Stamp};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::numeric::Fixed;
use kui_core::phase::{Action, ActionCx, Config, Lease, Phases, StateId, TextConfig};
use kui_core::undo::{Outcome, UndoEdit};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_types::MenuText;
use kui_widgets::{
    AppRoot, Component, DialogText, Dismissed, FieldState, NumField, NumFieldState, PopupState,
    Sheet, TextField, Ui,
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
        /// The plain field in the sheet.
        name: FieldState,
        /// A number field on the page beside the sheet.
        page: NumFieldState,
        /// What the app's edits' undo (`-`) and redo (`+`) did.
        log: Local<Vec<String>>,
    }
}

fn save(_: &mut ActionCx<'_>, _: StateId<Form>, (): (), (): ()) {}

fn ask(_: &mut ActionCx<'_>, _: StateId<Form>, (): (), _: Dismissed) {}

/// An app's edit behind the sheet.
struct Rename(StateId<Form>);

impl Rename {
    fn log(&self, cx: &mut Lease<'_>, sign: char) -> Outcome {
        cx.update(self.0, |form, marks| {
            form.log
                .edit(marks, |log| log.push(format!("{sign}Rename")));
        })
        .map_or(Outcome::Gone, |()| Outcome::Done)
    }
}

impl UndoEdit for Rename {
    fn name(&self) -> MenuText {
        MenuText::new("Rename")
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.log(cx, '-')
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.log(cx, '+')
    }
}

#[derive(PartialEq)]
struct FormScreen {
    form: StateId<Form>,
    style: StyleId,
    text: DialogText,
}

impl Component for FormScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let (form, style) = (self.form, self.style);
        let sheet = *ui.read(&ui.state(form).sheet);
        ui.column().gap(8.0).show(|ui| {
            let spec = Sheet::new("Edit", self.text, Action::new(form, (), ask))
                .confirm("Save", Action::new(form, (), save))
                .cancel("Cancel");
            ui.sheet(&sheet, spec).show(|ui| {
                ui.add(TextField::of(Form::name(form), style));
            });
            ui.add(NumField::of(Form::page(form), style));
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
    form: StateId<Form>,
}

impl Window {
    /// The app has pushed an edit and undone it (its redo list holds it),
    /// then opened the sheet, whose field has the focus.
    fn new() -> Self {
        let mut declared = DeclaredStyles::new();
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
                name: FieldState::with_text(cx, "kettle"),
                page: NumFieldState::new(cx, Fixed::new(1, 0)),
                log: cx.local(Vec::new()),
            });
            (themes, form)
        };
        let view = FormScreen {
            form,
            style,
            text: DialogText::new(title, style),
        };
        let phases = unrooted.root(AppRoot::new(themes, view));
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            form,
        };
        window.settle();
        window.phases.lease().undo_push(Rename(form));
        window.command(Command::Undo);
        assert_eq!(window.log(), ["-Rename"]);
        window.phases.lease().update(form, |state, marks| {
            state.sheet.edit(marks, PopupState::open);
        });
        window.settle();
        let field = window.name_node();
        window.phases.lease().focus(Some(field));
        window.settle();
        assert_eq!(window.phases.focused(), Some(field));
        window
    }

    /// Two frames, each with its dispatch, as a window runs them.
    fn settle(&mut self) {
        for _ in 0..2 {
            self.phases.frame(false, &mut self.delta);
            self.delta.reset();
            self.phases.dispatch(&mut self.pending, Instant::now());
        }
    }

    /// The sheet's text field: the one node that takes typing under a
    /// root other than the page's (the first).
    fn name_node(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let mut found = Vec::new();
        for root in nodes.roots().iter().skip(1) {
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                let flags = nodes.node(node).expect("mounted").flags();
                if flags.contains(NodeFlags::TEXT_ENTRY) {
                    found.push(node);
                }
                stack.extend(nodes.children(node).expect("mounted").iter());
            }
        }
        assert_eq!(found.len(), 1, "one field in the sheet");
        found[0]
    }

    fn send(&mut self, input: Input) {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.settle();
    }

    fn type_char(&mut self, c: char) {
        let input = Input::Key {
            key: Key::Character(c),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: self.pending.text(c.encode_utf8(&mut [0; 4])),
            command: None,
            stamp: Stamp::at(Instant::now()),
        };
        self.send(input);
    }

    fn command(&mut self, command: Command) {
        let input = Input::Command {
            command,
            text: self.pending.text(""),
            seen: self.phases.clipboard_writes(),
            repeat: false,
            stamp: Stamp::at(Instant::now()),
        };
        self.send(input);
    }

    fn text(&mut self) -> String {
        let lease = self.phases.lease();
        let form = lease.state(self.form).expect("the form");
        form.name.text(&lease).to_owned()
    }

    /// What the app's edits did since the last call.
    fn log(&mut self) -> Vec<String> {
        self.phases
            .lease()
            .update(self.form, |form, marks| {
                form.log.edit(marks, std::mem::take)
            })
            .expect("the form")
    }
}

/// Typing in the sheet's field is the field's to undo and redo, and leaves
/// the app's redo list behind the sheet: closed, the app redoes its edit.
#[test]
fn a_field_in_a_sheet_undoes_its_typing_and_spares_the_apps_redo() {
    let mut window = Window::new();
    window.type_char('s');
    assert_eq!(window.text(), "kettles");
    assert!(
        window.phases.lease().undo_state().can_redo,
        "the app's redo list stays"
    );
    window.command(Command::Undo);
    assert_eq!(window.text(), "kettle", "the field's undo");
    window.command(Command::Redo);
    assert_eq!(window.text(), "kettles", "and its redo");
    assert!(window.log().is_empty(), "no app edit ran inside the sheet");
    let form = window.form;
    window.phases.lease().update(form, |state, marks| {
        state.sheet.edit(marks, PopupState::close);
    });
    window.settle();
    window.settle();
    window.command(Command::Redo);
    assert_eq!(
        window.log(),
        ["+Rename"],
        "the app's redo, behind the sheet"
    );
}
