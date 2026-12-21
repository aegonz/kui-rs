//! Undo and Redo along the key route: which group each dispatched input's
//! pushes join, and what answers the command: a node on the route that
//! handles it, a text field by the order of its groups and the hub's, and
//! at the route's end the window's hub, for a held chord's repeats too,
//! unless a modal pop-up holds the keys.

use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Command, CommandId, Event, Handled, Input, Key, Modifiers, Pending, Stamp, Text,
};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::overlay::{Anchor, Motion, Place, PopupSpec, Side, Tier as Layer};
use kui_core::phase::{Body, BuildCx, Config, EventCx, Lease, Phases, Rd, StateId, lane};
use kui_core::slots::At;
use kui_core::undo::{Outcome, TextUndo, Tier, UndoEdit};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_types::{CommandIndex, MenuText};

/// The app's data: what its edits' undo (`-tag`) and redo (`+tag`) did.
#[derive(Default)]
struct Doc {
    log: Vec<String>,
    /// The edits' targets are gone.
    gone: bool,
}

/// An app edit that logs its runs.
struct Step {
    doc: StateId<Doc>,
    tag: &'static str,
}

impl Step {
    fn log(&self, cx: &mut Lease<'_>, sign: char) -> Outcome {
        cx.update(self.doc, |doc, _| {
            if doc.gone {
                return Outcome::Gone;
            }
            doc.log.push(format!("{sign}{}", self.tag));
            Outcome::Done
        })
        .unwrap_or(Outcome::Gone)
    }
}

impl UndoEdit for Step {
    fn name(&self) -> MenuText {
        MenuText::new(self.tag)
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.log(cx, '-')
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.log(cx, '+')
    }
}

/// The app's commands, as the page below takes them.
const PUSH_A: CommandId = CommandId(1);
const PUSH_B: CommandId = CommandId(2);
/// Three edits in one handler.
const PUSH_THREE: CommandId = CommandId(3);
/// An edit, and the focus cleared: the page pushes another as it loses it.
const PUSH_AND_LEAVE: CommandId = CommandId(4);
/// Nothing handles it.
const OTHER: CommandId = CommandId(5);

/// The app's node: it pushes an edit for each of the commands above, one at
/// its deadline, and one as it loses the focus when `commits`.
struct Page {
    doc: StateId<Doc>,
    commits: bool,
    /// It handles Undo itself.
    undoes: bool,
}

impl Page {
    fn push(&self, cx: &mut EventCx<'_>, tag: &'static str) {
        cx.undo_push(Step { doc: self.doc, tag });
    }
}

impl Body for Page {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::Command {
                command: Command::App(id),
                ..
            } => match id {
                PUSH_A => self.push(cx, "a"),
                PUSH_B => self.push(cx, "b"),
                PUSH_THREE => ["one", "two", "three"]
                    .into_iter()
                    .for_each(|tag| self.push(cx, tag)),
                PUSH_AND_LEAVE => {
                    self.push(cx, "pick");
                    cx.lease().focus(None);
                }
                _ => return Handled::No,
            },
            Event::Command {
                command: Command::Undo,
                ..
            } if self.undoes => {}
            Event::Deadline { .. } => self.push(cx, "deadline"),
            Event::FocusLost if self.commits => self.push(cx, "commit"),
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

/// A text field with a history: one group for a run of typing, stamped as
/// it opens, and extended while its stamp is the window's newest.
#[derive(Default)]
struct Notes {
    text: String,
    /// Each group's stamp, and the text's length as it opened.
    undo: Vec<(u64, usize)>,
    /// Each undone group's stamp, and the text it held.
    redo: Vec<(u64, String)>,
    epoch: u32,
}

impl Notes {
    fn report(&self) -> TextUndo {
        TextUndo {
            undo_top: self.undo.last().map(|group| group.0),
            redo_top: self.redo.last().map(|group| group.0),
            redo_epoch: self.epoch,
            composing: false,
            value: 0,
        }
    }

    fn typed(&mut self, cx: &mut EventCx<'_>, c: char) {
        let newest = cx.undo_state().newest;
        if self.undo.last().is_none_or(|group| group.0 != newest) {
            self.undo.push((cx.undo_stamp(), self.text.len()));
        }
        self.redo.clear();
        self.text.push(c);
        cx.set_text_undo(self.report());
    }

    fn command(&mut self, cx: &mut EventCx<'_>, command: Command) -> Handled {
        if cx.undo_tier(&self.report(), command) != Tier::Field {
            return Handled::No;
        }
        if command == Command::Undo {
            let (stamp, from) = self.undo.pop().expect("the tier counted it");
            self.redo.push((stamp, self.text.split_off(from)));
            self.epoch = cx.undo_state().epoch;
        } else {
            let (stamp, text) = self.redo.pop().expect("the tier counted it");
            self.undo.push((stamp, self.text.len()));
            self.text.push_str(&text);
        }
        cx.set_text_undo(self.report());
        Handled::Yes
    }
}

impl Body for Notes {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::FocusGained { .. } => cx.set_text_undo(self.report()),
            Event::Key {
                key: Key::Character(c),
                pressed: true,
                ..
            } => self.typed(cx, c),
            // Text the field takes on its own (an autosave's merge, say).
            Event::Deadline { .. } => self.typed(cx, '!'),
            Event::Command {
                command: command @ (Command::Undo | Command::Redo),
                ..
            } => return self.command(cx, command),
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

/// A window whose root is the page, with the field below it. The page has
/// the focus.
struct Win {
    phases: Phases,
    pending: Pending,
    doc: StateId<Doc>,
    page: NodeId,
    notes: NodeId,
}

fn stamp() -> Stamp {
    Stamp::at(Instant::now())
}

fn press(command: Command) -> Input {
    Input::Command {
        command,
        text: Text::EMPTY,
        seen: 0,
        repeat: false,
        stamp: stamp(),
    }
}

/// A held chord's repeat.
fn held(command: Command) -> Input {
    Input::Command {
        command,
        text: Text::EMPTY,
        seen: 0,
        repeat: true,
        stamp: stamp(),
    }
}

fn app(id: CommandId) -> Input {
    press(Command::App(id))
}

fn undo() -> Input {
    press(Command::Undo)
}

fn redo() -> Input {
    press(Command::Redo)
}

fn key(c: char) -> Input {
    Input::Key {
        key: Key::Character(c),
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }
}

impl Win {
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let (doc, page, notes) = {
            let mut lease = phases.lease();
            let doc = lease.insert_state(|_| Doc::default());
            let root = lease.root();
            let spec = MountSpec {
                flags: NodeFlags::FOCUSABLE | NodeFlags::KEYS,
                ..MountSpec::new(NodeKind::new(1))
            };
            let body = Page {
                doc,
                commits: false,
                undoes: false,
            };
            let page = lease.mount(Some(root), At::End, spec, body).expect("page");
            let notes = lease
                .mount(Some(page), At::End, spec, Notes::default())
                .expect("notes");
            lease.focus(Some(page));
            (doc, page, notes)
        };
        let mut win = Self {
            phases,
            pending: Pending::new(),
            doc,
            page,
            notes,
        };
        win.send(&[]);
        assert_eq!(win.phases.focused(), Some(page));
        win
    }

    /// `inputs` in one dispatch: what the edits logged.
    fn send(&mut self, inputs: &[Input]) -> Vec<String> {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.log()
    }

    fn log(&mut self) -> Vec<String> {
        self.phases
            .lease()
            .update(self.doc, |doc, _| std::mem::take(&mut doc.log))
            .expect("the doc")
    }

    fn focus(&mut self, to: NodeId) {
        self.phases.lease().focus(Some(to));
        self.send(&[]);
        assert_eq!(self.phases.focused(), Some(to));
    }

    fn page(&mut self, set: impl FnOnce(&mut Page)) {
        let page = self.page;
        set(self.phases.lease().body_mut::<Page>(page).expect("page"));
    }

    fn text(&self) -> &str {
        &self.phases.body::<Notes>(self.notes).expect("notes").text
    }
}

/// One input's pushes are one group, in one handler or in the focus events
/// the input's handler asked for; two inputs in one dispatch are two. So
/// one Undo reverses one input.
#[test]
fn one_input_is_one_group() {
    let mut win = Win::new();
    assert!(win.send(&[app(PUSH_THREE)]).is_empty());
    assert_eq!(win.send(&[undo()]), ["-three", "-two", "-one"]);
    assert_eq!(win.send(&[redo()]), ["+one", "+two", "+three"]);

    win.send(&[app(PUSH_A), app(PUSH_B)]);
    assert_eq!(win.send(&[undo()]), ["-b"], "two inputs, two groups");
    assert_eq!(win.send(&[undo()]), ["-a"]);

    win.page(|page| page.commits = true);
    win.send(&[app(PUSH_AND_LEAVE)]);
    assert_eq!(win.phases.focused(), None);
    assert_eq!(win.send(&[undo()]), ["-commit", "-pick"], "the blur's too");
    assert!(!win.phases.take_beep());
}

/// The window's own pushes, outside any input, are a group each: none
/// joins the input dispatched before it.
#[test]
fn a_push_outside_an_input_is_its_own_group() {
    let mut win = Win::new();
    win.send(&[app(PUSH_A)]);
    for tag in ["reply", "sync"] {
        let step = Step { doc: win.doc, tag };
        win.phases.lease().undo_push(step);
    }
    assert_eq!(win.send(&[undo()]), ["-sync"]);
    assert_eq!(win.send(&[undo()]), ["-reply"]);
    assert_eq!(win.send(&[undo()]), ["-a"]);
}

/// `input` a millisecond after `due`.
fn after(due: Instant, mut input: Input) -> Input {
    if let Input::Command { stamp, .. } = &mut input {
        *stamp = Stamp::at(due + Duration::from_millis(1));
    }
    input
}

/// A window's root with a pop-up on an anchor: an app's command or the
/// root's deadline pushes an edit and unmounts the anchor, which dismisses
/// the pop-up. Another command pushes an edit alone.
struct Picker {
    doc: StateId<Doc>,
    anchor: Option<NodeId>,
}

impl Body for Picker {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let doc = self.doc;
        let mut anchor = None;
        cx.children(|kids| {
            let kind = NodeKind::new(1);
            let on = kids
                .child_with(1, MountSpec::new(kind), (), || ())
                .expect("the anchor");
            let spec = PopupSpec::new(Anchor::node(on), Place::new(Side::Below));
            let _ = kids
                .portal(2, spec, MountSpec::new(kind), (), || List { doc })
                .expect("the pop-up");
            anchor = Some(on);
        });
        self.anchor = anchor;
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let tag = match *event {
            Event::Deadline { .. }
            | Event::Command {
                command: Command::App(PUSH_A),
                ..
            } => "pick",
            Event::Command {
                command: Command::App(PUSH_B),
                ..
            } => "b",
            _ => return Handled::No,
        };
        cx.undo_push(Step { doc: self.doc, tag });
        if tag == "b" {
            return Handled::Yes;
        }
        let anchor = self.anchor.take().expect("built");
        cx.lease().unmount(anchor).expect("the anchor unmounts");
        Handled::Yes
    }
}

/// The pop-up: it pushes an edit as it hears its dismissal.
struct List {
    doc: StateId<Doc>,
}

impl Body for List {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Dismiss { .. }) {
            let step = Step {
                doc: self.doc,
                tag: "closed",
            };
            cx.undo_push(step);
        }
        Handled::No
    }
}

/// A window whose root is a [`Picker`], its pop-up open.
struct PopupWin {
    phases: Phases,
    pending: Pending,
    doc: StateId<Doc>,
}

impl PopupWin {
    fn new() -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(200, 200, 1.0);
        let doc = unrooted.lease().insert_state(|_| Doc::default());
        let mut phases = unrooted.root(Picker { doc, anchor: None });
        let root = phases.root();
        phases
            .lease()
            .set_flags(root, NodeFlags::KEYS)
            .expect("the root");
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 1 << 10,
            segments: 8,
            runs: 8,
            edits: 8,
            ids: 8,
        });
        let _ = phases.frame(true, &mut delta);
        assert_eq!(phases.popups().open, 1);
        Self {
            phases,
            pending: Pending::new(),
            doc,
        }
    }

    /// `input` in one dispatch: what the edits logged.
    fn send(&mut self, input: Input) -> Vec<String> {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.phases
            .lease()
            .update(self.doc, |doc, _| std::mem::take(&mut doc.log))
            .expect("the doc")
    }
}

/// A dismissal an input causes is that input's: what the pop-up pushes as
/// it hears it is undone with what the input's handler pushed.
#[test]
fn a_dismissal_joins_the_input_that_caused_it() {
    let mut win = PopupWin::new();
    assert!(win.send(app(PUSH_A)).is_empty());
    assert_eq!(win.phases.popups().open, 0, "dismissed");
    assert_eq!(win.send(undo()), ["-closed", "-pick"]);
    assert!(win.send(undo()).is_empty(), "one group");
}

/// A deadline that falls due before an input fires in that input's turn,
/// and is none of it: its push is a group of its own.
#[test]
fn a_deadline_before_an_input_is_its_own_group() {
    let mut win = Win::new();
    let due = Instant::now();
    let page = win.page;
    assert!(win.phases.lease().arm_deadline(page, Some(due)));
    win.send(&[after(due, app(PUSH_A))]);
    assert_eq!(win.send(&[undo()]), ["-a"]);
    assert_eq!(win.send(&[undo()]), ["-deadline"]);
}

/// Nor is a dismissal such a deadline causes the input's: the pop-up hears
/// it before the input is delivered, and what it pushes is undone apart.
#[test]
fn a_deadlines_dismissal_is_not_the_next_inputs() {
    let mut win = PopupWin::new();
    let due = Instant::now();
    let root = win.phases.root();
    assert!(win.phases.lease().arm_deadline(root, Some(due)));
    assert!(win.send(after(due, app(PUSH_B))).is_empty());
    assert_eq!(win.phases.popups().open, 0, "dismissed");
    assert_eq!(win.send(undo()), ["-b"]);
    assert_eq!(win.send(undo()), ["-closed"]);
    assert_eq!(win.send(undo()), ["-pick"]);
    assert!(win.send(undo()).is_empty());
}

/// A push and an Undo in one dispatch undo that push alone, and a push
/// after the Undo opens a group.
#[test]
fn a_push_and_an_undo_in_one_dispatch() {
    let mut win = Win::new();
    win.send(&[app(PUSH_A)]);
    assert_eq!(win.send(&[app(PUSH_B), undo()]), ["-b"]);
    assert_eq!(win.send(&[undo(), app(PUSH_B), undo()]), ["-a", "-b"]);
}

/// A held chord's repeats undo group after group, as each press
/// does. Only the beep is a press's alone: with nothing left a repeat is
/// silent and a press beeps. A group whose target is gone beeps whichever
/// ran it, and is dropped.
#[test]
fn repeats_reach_the_hub() {
    let mut win = Win::new();
    let pushes = [
        app(PUSH_A),
        app(PUSH_B),
        app(PUSH_A),
        app(PUSH_B),
        app(PUSH_A),
    ];
    win.send(&pushes);
    assert_eq!(win.send(&[undo()]), ["-a"]);
    assert_eq!(win.send(&[held(Command::Undo)]), ["-b"]);
    assert_eq!(win.send(&[held(Command::Undo); 5]), ["-a", "-b", "-a"]);
    assert!(!win.phases.take_beep(), "a repeat with nothing to undo");
    assert!(win.send(&[undo()]).is_empty());
    assert!(win.phases.take_beep(), "a press with nothing to undo");
    assert_eq!(win.send(&[redo(), held(Command::Redo)]), ["+a", "+b"]);
    assert!(!win.phases.take_beep());

    win.phases
        .lease()
        .update(win.doc, |doc, _| doc.gone = true)
        .expect("the doc");
    assert!(win.send(&[held(Command::Undo)]).is_empty());
    assert!(win.phases.take_beep(), "a gone target beeps");
    win.phases
        .lease()
        .update(win.doc, |doc, _| doc.gone = false)
        .expect("the doc");
    assert_eq!(win.send(&[undo()]), ["-a"], "the gone group was dropped");
}

/// The hub is the route's end: a node that handles Undo keeps it, the
/// window's hotkey node behind the focus too, and a command that is neither
/// Undo nor Redo leaves the hub alone and beeps. With no focus at all the
/// hub still answers.
#[test]
fn the_hub_answers_last() {
    let mut win = Win::new();
    win.send(&[app(PUSH_A)]);
    win.page(|page| page.undoes = true);
    assert!(win.send(&[undo()]).is_empty(), "the page handled it");
    assert!(!win.phases.take_beep());
    win.page(|page| page.undoes = false);
    assert!(win.send(&[app(OTHER)]).is_empty());
    assert!(win.phases.take_beep(), "nothing handles it");
    win.phases.lease().focus(None);
    let hotkeys = {
        let mut lease = win.phases.lease();
        let root = lease.root();
        let spec = MountSpec {
            flags: NodeFlags::HOTKEYS,
            ..MountSpec::new(NodeKind::new(1))
        };
        let body = Page {
            doc: win.doc,
            commits: false,
            undoes: true,
        };
        lease.mount(Some(root), At::End, spec, body)
    }
    .expect("the hotkey node");
    assert!(win.send(&[undo()]).is_empty(), "the hotkey node handled it");
    assert!(!win.phases.take_beep());
    let _ = win.phases.lease().unmount(hotkeys);
    assert_eq!(win.send(&[undo()]), ["-a"], "no focus");
    assert!(!win.phases.take_beep());
}

/// A field with a history and the hub answer in one order, the
/// newest change first, whichever holds it, while the field keeps the
/// focus. Redo goes back the other way, and a new change in either place
/// voids both redo lists.
#[test]
fn the_newer_tier_answers_first() {
    let mut win = Win::new();
    let notes = win.notes;
    win.focus(notes);
    win.send(&[key('x'), key('y')]);
    // The field passes the app's command on to the page around it.
    win.send(&[app(PUSH_A)]);
    win.send(&[key('z')]);
    assert_eq!(win.text(), "xyz");

    assert!(win.send(&[undo()]).is_empty());
    assert_eq!(win.text(), "xy", "the typing after the push");
    assert_eq!(win.send(&[undo()]), ["-a"], "then the push");
    assert_eq!(win.text(), "xy");
    assert!(win.send(&[undo()]).is_empty());
    assert_eq!(win.text(), "", "then the typing before it");
    assert!(!win.phases.take_beep());
    assert!(win.send(&[undo()]).is_empty());
    assert!(win.phases.take_beep(), "nothing left");

    assert!(win.send(&[redo()]).is_empty());
    assert_eq!(win.text(), "xy");
    assert_eq!(win.send(&[redo()]), ["+a"]);
    assert!(win.send(&[redo()]).is_empty());
    assert_eq!(win.text(), "xyz", "redone in the order it was undone");

    // An app change voids the field's redo.
    win.send(&[undo()]);
    assert_eq!(win.text(), "xy");
    win.send(&[app(PUSH_B), redo()]);
    assert_eq!(win.text(), "xy");
    assert!(win.phases.take_beep(), "nothing to redo");
    // Typing voids the hub's.
    assert_eq!(win.send(&[undo()]), ["-b"]);
    assert!(win.send(&[key('w'), redo()]).is_empty());
    assert!(win.phases.take_beep(), "nothing to redo");
    assert_eq!(win.text(), "xyw");
}

/// The Edit pair as the window last handed it over: each item's name, or
/// `None` while greyed.
#[derive(Default)]
struct Menu {
    names: [MenuText; 2],
    edit: u8,
}

impl Menu {
    /// Compose the menu, as the loop does at its iteration's end, and read
    /// it.
    fn read(&mut self, phases: &mut Phases) -> (Option<String>, Option<String>) {
        phases.compose_edit_menu();
        if let Some((edit, changed)) = phases.take_menu_titles() {
            self.edit = edit;
            for (entry, text, _) in changed {
                if entry == CommandIndex::UNDO_TITLE || entry == CommandIndex::REDO_TITLE {
                    self.names[entry] = text;
                }
            }
        }
        let item = |entry: usize| {
            (self.edit >> entry & 1 == 1).then(|| self.names[entry].as_str().to_owned())
        };
        (
            item(CommandIndex::UNDO_TITLE),
            item(CommandIndex::REDO_TITLE),
        )
    }
}

fn named(undo: Option<&str>, redo: Option<&str>) -> (Option<String>, Option<String>) {
    (undo.map(str::to_owned), redo.map(str::to_owned))
}

kui_core::state! {
    /// Whether the sheet is open.
    struct Open {
        open: Local<bool>,
    }
}

/// A window's root: a field, and while the sheet is open, a modal pop-up
/// on it whose panel is a field of its own. The sheet plays `exit` as it
/// closes.
struct Front {
    open: StateId<Open>,
    exit: Motion,
    field: Option<NodeId>,
    sheet: Option<NodeId>,
}

impl Body for Front {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let open = *rd.local(&rd.state(self.open).open);
        let exit = self.exit;
        let (mut field, mut sheet) = (None, None);
        cx.children(|kids| {
            let spec = MountSpec {
                flags: NodeFlags::FOCUSABLE | NodeFlags::KEYS,
                ..MountSpec::new(NodeKind::new(1))
            };
            let on = kids
                .child_with(1, spec, (), Notes::default)
                .expect("the field");
            field = Some(on);
            if !open {
                return;
            }
            let mut popup = PopupSpec::new(Anchor::node(on), Place::new(Side::Below));
            popup.tier = Layer::Modal;
            popup.modal = true;
            popup.exit = exit;
            let root = MountSpec::new(NodeKind::new(2));
            if let Some((_, mut panel)) = kids.portal(2, popup, root, (), || ()).expect("the sheet")
            {
                sheet = Some(
                    panel
                        .child_with(1, spec, (), Notes::default)
                        .expect("the sheet's field"),
                );
            }
        });
        self.field = field;
        self.sheet = sheet;
    }
}

/// A window whose root is a [`Front`], laid out in frames, with the menu
/// it hands over. The app's edits log in `doc`.
struct SheetWin {
    phases: Phases,
    pending: Pending,
    delta: FrameDelta,
    doc: StateId<Doc>,
    open: StateId<Open>,
    menu: Menu,
}

impl SheetWin {
    fn new(exit: Motion) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let (doc, open) = {
            let mut lease = unrooted.lease();
            let doc = lease.insert_state(|_| Doc::default());
            let open = lease.insert_state(|cx| Open {
                open: cx.local(false),
            });
            (doc, open)
        };
        let phases = unrooted.root(Front {
            open,
            exit,
            field: None,
            sheet: None,
        });
        let delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 1 << 12,
            segments: 16,
            runs: 16,
            edits: 16,
            ids: 16,
        });
        let mut win = Self {
            phases,
            pending: Pending::new(),
            delta,
            doc,
            open,
            menu: Menu::default(),
        };
        win.frame();
        win
    }

    /// A frame on the clock: a sheet's exit plays on it.
    fn frame(&mut self) {
        self.delta.reset();
        let _ = self
            .phases
            .frame_sampled(false, Instant::now(), &mut self.delta);
    }

    fn front(&self) -> &Front {
        let root = self.phases.root();
        self.phases.body::<Front>(root).expect("the front")
    }

    /// Open or close the sheet, and lay it out.
    fn sheet(&mut self, open: bool) {
        let st = self.open;
        self.phases
            .lease()
            .update(st, |state, marks| state.open.set(marks, open));
        self.frame();
        self.send(&[]);
    }

    /// Focus `to` (a field's node).
    fn focus(&mut self, to: NodeId) {
        self.phases.lease().focus(Some(to));
        self.send(&[]);
        assert_eq!(self.phases.focused(), Some(to));
    }

    /// `inputs` in one dispatch: what the edits logged.
    fn send(&mut self, inputs: &[Input]) -> Vec<String> {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.phases
            .lease()
            .update(self.doc, |doc, _| std::mem::take(&mut doc.log))
            .expect("the doc")
    }

    /// An app edit pushed outside any input (an ingest's apply).
    fn push(&mut self, tag: &'static str) {
        let doc = self.doc;
        self.phases.lease().undo_push(Step { doc, tag });
    }

    fn menu(&mut self) -> (Option<String>, Option<String>) {
        self.menu.read(&mut self.phases)
    }

    fn text(&self, node: NodeId) -> &str {
        &self.phases.body::<Notes>(node).expect("a field").text
    }
}

/// Test 20: while a modal pop-up (a sheet, an alert) is open, the app
/// behind it is out of the keys' reach, its undo history too. Undo in the
/// sheet's empty field beeps, the hub is untouched, and the Edit menu
/// greys; as the sheet closes, both reach the hub again.
#[test]
fn a_modal_blocks_the_apps_undo() {
    let mut win = SheetWin::new(Motion::NONE);
    win.push("a");
    assert_eq!(win.menu(), named(Some("a"), None));
    win.sheet(true);
    let sheet = win.front().sheet.expect("open");
    win.focus(sheet);
    assert_eq!(win.menu(), (None, None), "greyed");
    assert!(win.send(&[undo()]).is_empty(), "the hub is untouched");
    assert!(win.phases.take_beep(), "nothing to undo in the sheet");
    assert!(win.send(&[held(Command::Undo)]).is_empty());
    assert!(!win.phases.take_beep(), "a repeat is silent");
    assert!(win.phases.lease().undo_state().can_undo);

    win.sheet(false);
    assert_eq!(win.phases.popups().open, 0);
    assert_eq!(win.menu(), named(Some("a"), None), "closed");
    assert_eq!(win.send(&[undo()]), ["-a"]);
    assert_eq!(win.menu(), named(None, Some("a")));
}

/// The sheet's own field still answers for its typing, before the hub's
/// newer group too, since the hub is out of reach: the menu names the
/// typing, and Undo undoes it.
#[test]
fn a_field_in_a_modal_answers_for_its_typing() {
    let mut win = SheetWin::new(Motion::NONE);
    win.sheet(true);
    let sheet = win.front().sheet.expect("open");
    win.focus(sheet);
    win.send(&[key('x')]);
    win.push("reply");
    assert_eq!(win.menu(), named(Some("Typing"), None));
    assert!(win.send(&[undo()]).is_empty(), "not the hub's");
    assert_eq!(win.text(sheet), "", "the typing");
    assert!(!win.phases.take_beep());
    assert_eq!(win.menu(), named(None, Some("Typing")));
    assert!(win.send(&[undo()]).is_empty());
    assert!(win.phases.take_beep(), "nothing left in reach");

    win.sheet(false);
    assert_eq!(win.menu(), named(Some("reply"), None));
    assert_eq!(win.send(&[undo()]), ["-reply"]);
}

/// A closing sheet holds nothing: while it plays its exit, its root inert,
/// the keys and the menu reach the hub again.
#[test]
fn a_closing_modal_blocks_nothing() {
    let mut win = SheetWin::new(Motion::fade(Motion::MAX_MS));
    win.push("a");
    win.sheet(true);
    let sheet = win.front().sheet.expect("open");
    win.focus(sheet);
    assert_eq!(win.menu(), (None, None));
    win.sheet(false);
    assert_eq!(win.phases.popups().closing, 1, "fading");
    assert_eq!(win.menu(), named(Some("a"), None), "the menu");
    assert_eq!(win.send(&[undo()]), ["-a"], "the key");
    assert!(!win.phases.take_beep());
    assert_eq!(win.phases.popups().closing, 1, "still fading");
}

/// Redo too: the hub's redo list is out of reach under a sheet.
#[test]
fn a_modal_blocks_the_apps_redo() {
    let mut win = SheetWin::new(Motion::NONE);
    win.push("a");
    assert_eq!(win.send(&[undo()]), ["-a"]);
    assert_eq!(win.menu(), named(None, Some("a")));
    win.sheet(true);
    let sheet = win.front().sheet.expect("open");
    win.focus(sheet);
    assert_eq!(win.menu(), (None, None), "greyed");
    let tier = win
        .phases
        .lease()
        .undo_tier(&TextUndo::default(), Command::Redo);
    assert_eq!(tier, Tier::Neither, "the tier reads the hub as empty");
    assert!(win.send(&[redo()]).is_empty(), "the hub is untouched");
    assert!(win.phases.take_beep());
    win.sheet(false);
    assert_eq!(win.menu(), named(None, Some("a")));
    assert_eq!(win.send(&[redo()]), ["+a"]);
}

/// Typing in a sheet's field spares the app's redo list behind the sheet
/// (F-922): the sheet's typing is not the app's change. It still moves the
/// window's epoch and sequence, and typing in the app's own field, with no
/// sheet, drops the list.
#[test]
fn a_sheets_typing_spares_the_apps_redo() {
    let mut win = SheetWin::new(Motion::NONE);
    win.push("a");
    assert_eq!(win.send(&[undo()]), ["-a"]);
    let before = win.phases.lease().undo_state();
    win.sheet(true);
    let sheet = win.front().sheet.expect("open");
    win.focus(sheet);
    win.send(&[key('x')]);
    assert_eq!(win.text(sheet), "x");
    let typed = win.phases.lease().undo_state();
    assert!(typed.can_redo, "the app's redo stays");
    assert_ne!(typed.epoch, before.epoch, "the epoch moves");
    assert!(typed.newest > before.newest, "the sequence moves");
    win.sheet(false);
    assert_eq!(win.menu(), named(None, Some("a")));
    assert_eq!(win.send(&[redo()]), ["+a"]);

    assert_eq!(win.send(&[undo()]), ["-a"]);
    let field = win.front().field.expect("the app's field");
    win.focus(field);
    win.send(&[key('y')]);
    assert!(
        !win.phases.lease().undo_state().can_redo,
        "the app's own typing drops it"
    );
}

/// A field below the sheet that takes text while the sheet is up (from a
/// deadline here) drops the app's redo list: that is the app's change, not
/// the sheet's.
#[test]
fn a_field_below_the_sheet_drops_the_apps_redo() {
    let mut win = SheetWin::new(Motion::NONE);
    win.push("a");
    assert_eq!(win.send(&[undo()]), ["-a"]);
    win.sheet(true);
    let field = win.front().field.expect("the app's field");
    let due = Instant::now();
    assert!(win.phases.lease().arm_deadline(field, Some(due)));
    win.send(&[key('x')]);
    assert_eq!(win.text(field), "!", "its deadline typed");
    assert!(
        !win.phases.lease().undo_state().can_redo,
        "the app's change drops it"
    );
}

/// A modal root over the app, with the focus nowhere.
fn modal_spec() -> MountSpec {
    MountSpec {
        flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
        ..MountSpec::new(NodeKind::new(1))
    }
}

/// A root mounted over a modal one leaves the app below it; a modal root
/// mounted below the app's own root holds nothing, as it traps no focus
/// and takes no keys.
#[test]
fn only_a_modal_over_the_app_blocks_it() {
    let mut win = Win::new();
    let mut menu = Menu::default();
    win.send(&[app(PUSH_A)]);
    win.phases.lease().focus(None);
    win.send(&[]);
    let (modal, over) = {
        let mut lease = win.phases.lease();
        let modal = lease.mount(None, At::End, modal_spec(), ()).expect("modal");
        let plain = MountSpec::new(NodeKind::new(1));
        let over = lease.mount(None, At::End, plain, ()).expect("over");
        (modal, over)
    };
    assert_eq!(menu.read(&mut win.phases), (None, None), "greyed");
    assert!(win.send(&[undo()]).is_empty());
    assert!(win.phases.take_beep(), "the app is below it");
    for node in [over, modal] {
        win.phases.lease().unmount(node).expect("unmounted");
    }

    let below = win
        .phases
        .lease()
        .mount(None, At::Start, modal_spec(), ())
        .expect("a modal root below the app's");
    assert_eq!(menu.read(&mut win.phases), named(Some("a"), None));
    assert_eq!(win.send(&[undo()]), ["-a"], "the hub is in reach");
    assert!(!win.phases.take_beep());
    win.phases.lease().unmount(below).expect("unmounted");
}

/// A modal root's mount leaves a focus below it until the next input or
/// re-test, which the key runs first: the menu does not name that field's
/// typing meanwhile, as the key cannot reach it.
#[test]
fn a_field_below_a_new_modal_is_out_of_reach() {
    let mut win = Win::new();
    let mut menu = Menu::default();
    let notes = win.notes;
    win.focus(notes);
    win.send(&[key('x')]);
    assert_eq!(menu.read(&mut win.phases), named(Some("Typing"), None));
    win.phases
        .lease()
        .mount(None, At::End, modal_spec(), ())
        .expect("a modal root");
    assert_eq!(win.phases.focused(), Some(notes), "no re-test yet");
    assert_eq!(menu.read(&mut win.phases), (None, None), "greyed");
    assert!(win.send(&[undo()]).is_empty());
    assert!(win.phases.take_beep());
    assert_eq!(win.text(), "x", "the key did not reach it");
}

/// A modal root mounted or unmounted with the focus nowhere moves no
/// focus, and the menu still follows it.
#[test]
fn the_menu_follows_a_modal_with_no_focus() {
    let mut win = Win::new();
    let mut menu = Menu::default();
    win.send(&[app(PUSH_A)]);
    win.phases.lease().focus(None);
    win.send(&[]);
    assert_eq!(menu.read(&mut win.phases), named(Some("a"), None));
    let modal = win
        .phases
        .lease()
        .mount(None, At::End, modal_spec(), ())
        .expect("a modal root");
    assert_eq!(menu.read(&mut win.phases), (None, None), "greyed");
    assert!(win.send(&[undo()]).is_empty());
    assert!(win.phases.take_beep());
    win.phases.lease().unmount(modal).expect("unmounted");
    assert_eq!(menu.read(&mut win.phases), named(Some("a"), None), "back");
    assert_eq!(win.send(&[undo()]), ["-a"]);
}
