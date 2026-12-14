//! Undo and Redo along the key route: which group each dispatched input's
//! pushes join, and what answers the command: a node on the route that
//! handles it, a text field by the order of its groups and the hub's, and
//! at the route's end the window's hub, for a held chord's repeats too.

use std::time::{Duration, Instant};

use kui_core::input::{
    Command, CommandId, Event, Handled, Input, Key, Modifiers, Pending, Stamp, Text,
};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::overlay::{Anchor, Place, PopupSpec, Side};
use kui_core::phase::{Body, BuildCx, Config, EventCx, Lease, Phases, Rd, StateId, lane};
use kui_core::slots::At;
use kui_core::undo::{Outcome, TextUndo, Tier, UndoEdit};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_types::MenuText;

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
