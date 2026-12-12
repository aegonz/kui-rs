//! Text input's sequence (`dispatch/ime.rs`): each input's fate, the
//! barrier, `foreign`, the text query's triggers and the publish, against
//! fields that keep an [`EditBuffer`] and answer the query from it.

use std::sync::Arc;

use kui_text::edit::{Edit, EditBuffer, PlainLine};
use kui_types::{ImeMode, ImeSnapshot, Rect};

use super::dispatch_tests::{As, PLAIN, Pad, Win, down, mv, stamp, up, wheel};
use super::*;
use crate::input::{
    BlurCause, Command, EditDirection, EditUnit, ImeReplace, Input, Key, Modifiers, NamedKey,
    Point, Text, TextCommand, TextEntry, TextEvent, TextInput, Utf16Range,
};
use crate::slots::At;

const FIELD: NodeFlags = NodeFlags::from_bits(
    NodeFlags::FOCUSABLE.bits()
        | NodeFlags::CLICK_FOCUS.bits()
        | NodeFlags::KEYS.bits()
        | NodeFlags::POINTER.bits()
        | NodeFlags::TEXT_INPUT.bits(),
);

/// A text field: it applies what it is sent to its buffer, Escape and a
/// menu's Undo unmark it (as an Undo that ends the composition would), and
/// a down puts the caret at the start. Every text event, key, command, down
/// and focus event is a line in the window's log, as "name what".
struct Field {
    name: &'static str,
    size: Size,
    buffer: EditBuffer,
    /// It inserts each text twice: a field that changes what it was sent.
    doubles: bool,
    /// Its edit count ([`ImeSnapshotLocal::revision`]).
    revision: u32,
    /// It edits a password: its answer is secure and carries its text in
    /// the window, for the core to hide.
    secure: bool,
    log: super::dispatch_tests::Log,
}

impl Body for Field {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.size
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let line = match *event {
            Event::Text(text) => format!("text {text:?}"),
            Event::Key {
                key,
                pressed: true,
                text,
                ..
            } => format!("key {key:?} {text:?}"),
            Event::Command { command, .. } => format!("command {command:?}"),
            Event::Down { .. } => "down".to_owned(),
            Event::FocusGained { .. } => "gained".to_owned(),
            Event::FocusLost => "lost".to_owned(),
            _ => return Handled::No,
        };
        self.log
            .lock()
            .unwrap()
            .push(format!("{} {line}", self.name));
        let doubled;
        let edit = match *event {
            Event::Text(&TextEvent::Insert { text, replace }) => {
                doubled = if self.doubles {
                    text.repeat(2)
                } else {
                    text.to_owned()
                };
                Some(Edit::Insert {
                    text: &doubled,
                    replace,
                })
            }
            Event::Text(&TextEvent::Mark {
                text,
                selected,
                replace,
            }) => Some(Edit::SetMarked {
                text,
                selected,
                clauses: &[],
                replace,
            }),
            Event::Text(TextEvent::Unmark) => Some(Edit::Unmark),
            Event::Text(&TextEvent::Command(command)) => Edit::from_command(command),
            Event::Key {
                key: Key::Named(NamedKey::Escape),
                ..
            }
            | Event::Command {
                command: Command::Undo,
                ..
            } => Some(Edit::Unmark),
            Event::Down { .. } => Some(Edit::SetSelection { anchor: 0, head: 0 }),
            _ => None,
        };
        let Some(edit) = edit else {
            return Handled::No;
        };
        // One for each insert and mark it was sent, one more for a doubled
        // insert, and one for any other change to its text.
        let sent = matches!(
            *event,
            Event::Text(TextEvent::Insert { .. } | TextEvent::Mark { .. })
        );
        let changed = self.doubles && matches!(*event, Event::Text(TextEvent::Insert { .. }));
        let applied = self.buffer.apply(edit, &PlainLine);
        let edits = if sent {
            1 + u32::from(changed)
        } else {
            u32::from(applied.text)
        };
        self.revision = self.revision.wrapping_add(edits);
        Handled::Yes
    }

    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        let buffer = &self.buffer;
        let caret = Rect::new(Point::new(0.0, 0.0), Size::new(1.0, cx.size().height));
        let mut answer = ImeSnapshotLocal {
            utf16_len: u32::try_from(buffer.utf16_len()).unwrap(),
            selected: buffer.utf16_range(buffer.selection().range()),
            marked: buffer.marked().map(|marked| buffer.utf16_range(marked)),
            revision: self.revision,
            secure: self.secure,
            ..ImeSnapshotLocal::empty(caret)
        };
        if self.secure {
            for (unit, slot) in buffer.text().encode_utf16().zip(&mut answer.window) {
                *slot = unit;
                answer.window_len += 1;
            }
        }
        Some(answer)
    }
}

/// A window with two fields, "a" at (10, 10) and "b" at (10, 60), and a
/// button under them at (10, 110) that takes the focus and handles every
/// key; "a" has the focus, from a click.
struct Ime {
    w: Win,
    a: NodeId,
    b: NodeId,
    /// A focusable button with no text.
    button: NodeId,
    /// What the focus on "a" published.
    first: ImeSnapshot,
    /// The host's last number.
    seq: u64,
}

impl Ime {
    fn new() -> Self {
        let mut w = Win::new();
        let a = field(&mut w, "a", [10.0, 10.0, 200.0, 30.0], false);
        let b = field(&mut w, "b", [10.0, 60.0, 200.0, 30.0], false);
        let root = w.root();
        let button = As {
            flags: NodeFlags::FOCUSABLE | NodeFlags::KEYS | NodeFlags::POINTER,
            handles: true,
            ..PLAIN
        };
        let button = w.add(root, "button", [10.0, 110.0, 100.0, 30.0], button);
        w.frame();
        w.send(&[down(20.0, 20.0), up(20.0, 20.0)]);
        assert_eq!(w.phases.focused(), Some(a));
        w.frame();
        let first = w.phases.take_ime().expect("the owner changed");
        w.take();
        Self {
            w,
            a,
            b,
            button,
            first,
            seq: 0,
        }
    }

    /// The next number, as the host's.
    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// `input` with `text`, starting its own composition or part of none.
    fn fresh(&mut self, input: impl FnOnce(Text) -> TextInput, text: &str) -> Input {
        let seq = self.next();
        self.entry(input, text, TextEntry::fresh(seq))
    }

    /// `input` with `text`, continuing the composition `start` began.
    fn continues(
        &mut self,
        input: impl FnOnce(Text) -> TextInput,
        text: &str,
        start: u64,
    ) -> Input {
        let seq = self.next();
        self.entry(input, text, TextEntry::continues(seq, start))
    }

    fn entry(
        &mut self,
        input: impl FnOnce(Text) -> TextInput,
        text: &str,
        entry: TextEntry,
    ) -> Input {
        Input::Text {
            input: input(self.w.pending.text(text)),
            entry,
            stamp: stamp(),
        }
    }

    /// A key typed `text`, with no modifiers held.
    fn typed(&mut self, text: &str) -> Input {
        self.fresh(typed, text)
    }

    fn text(&self, node: NodeId) -> String {
        self.w
            .phases
            .body::<Field>(node)
            .unwrap()
            .buffer
            .text()
            .to_owned()
    }

    /// A frame, then what it publishes.
    fn publish(&mut self) -> Option<ImeSnapshot> {
        self.w.frame();
        self.w.phases.take_ime()
    }
}

/// Mount a [`Field`] named `name` under the root at `[x, y, width,
/// height]`.
fn field(w: &mut Win, name: &'static str, rect: [f32; 4], doubles: bool) -> NodeId {
    let root = w.root();
    field_in(w, root, name, rect, doubles)
}

/// [`field`] under `parent`, a [`Pad`].
fn field_in(
    w: &mut Win,
    parent: NodeId,
    name: &'static str,
    rect: [f32; 4],
    doubles: bool,
) -> NodeId {
    let spec = MountSpec {
        flags: FIELD,
        ..MountSpec::new(NodeKind::new(2))
    };
    field_with(w, parent, name, rect, doubles, spec)
}

/// [`field_in`] mounted with `spec`.
fn field_with(
    w: &mut Win,
    parent: NodeId,
    name: &'static str,
    rect: [f32; 4],
    doubles: bool,
    spec: MountSpec,
) -> NodeId {
    let body = Field {
        name,
        size: Size::new(rect[2], rect[3]),
        buffer: EditBuffer::new(true),
        doubles,
        revision: 0,
        secure: false,
        log: Arc::clone(&w.log),
    };
    let mut lease = w.phases.lease();
    let node = lease.mount(Some(parent), At::End, spec, body).unwrap();
    lease
        .body_mut::<Pad>(parent)
        .unwrap()
        .kids
        .push([rect[0], rect[1]]);
    node
}

/// A button that logs each key, pressed or released, with whether Shift
/// was held, and unmounts itself on a press when `closes`.
struct Close {
    closes: bool,
    log: super::dispatch_tests::Log,
}

impl Body for Close {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(50.0, 30.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Key {
            key,
            pressed,
            modifiers,
            text,
            ..
        } = *event
        else {
            return Handled::No;
        };
        let shift = modifiers == Modifiers::SHIFT;
        let what = if pressed { "press" } else { "release" };
        self.log
            .lock()
            .unwrap()
            .push(format!("close {what} {key:?} {text:?} shift {shift}"));
        if pressed && self.closes {
            let node = cx.node();
            cx.lease().unmount(node).unwrap();
        }
        Handled::Yes
    }
}

fn typed(text: Text) -> TextInput {
    TextInput::Insert {
        text,
        typed: Some(Modifiers::NONE),
        replace: None,
    }
}

fn insert(text: Text) -> TextInput {
    TextInput::Insert {
        text,
        typed: None,
        replace: None,
    }
}

/// A composition's caret as an input method sends it: past its end.
const AT_END: Utf16Range = Utf16Range::empty(u32::MAX);

/// Marked text with the caret at its end.
fn mark(text: Text) -> TextInput {
    TextInput::Mark {
        text,
        selected: AT_END,
        replace: None,
    }
}

/// The log line of `name`'s mark of `text`.
fn marked(name: &str, text: &str) -> String {
    format!("{name} text Mark {{ text: {text:?}, selected: {AT_END:?}, replace: None }}")
}

fn key(key: Key) -> Input {
    Input::Key {
        key,
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }
}

fn tab() -> Input {
    key(Key::Named(NamedKey::Tab))
}

/// Type-ahead across a focus change keeps every key: "5" sent before the
/// host heard of the move (in the same dispatch as the Tab, or the click),
/// "0" and "0" after it, all reach "b" ("500"). Each is fresh, so no
/// barrier drops it; a rule that drops what the host sent before it heard
/// of the move (an epoch that rises at each focus move) gives "00".
#[test]
fn type_ahead_across_a_tab_or_a_click_keeps_every_key() {
    for by_click in [false, true] {
        let mut t = Ime::new();
        let five = t.typed("5");
        let moved: &[Input] = if by_click {
            &[down(20.0, 70.0), up(20.0, 70.0), five]
        } else {
            &[tab(), five]
        };
        t.w.send(moved);
        assert_eq!(t.w.phases.focused(), Some(t.b), "by click: {by_click}");
        let published = t.publish().expect("the owner changed");
        assert_eq!(published.seq, t.seq);
        let zeros = [t.typed("0"), t.typed("0")];
        t.w.send(&zeros);
        assert_eq!(t.text(t.b), "500", "by click: {by_click}");
        assert_eq!(t.text(t.a), "");
        assert_eq!(t.w.phases.ime_dead(), 0);
    }
}

/// A composition the focus left ends there: the framework unmarks the old
/// owner before its `FocusLost`, keeping the text as typed, and the
/// composition's later inputs, already sent, are dropped and counted, not
/// typed into the new focus. A fresh input after them reaches it.
#[test]
fn a_composition_the_focus_left_is_kept_and_its_rest_dropped() {
    let mut t = Ime::new();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    t.w.send(&[k]);
    t.w.take();
    assert_eq!(
        t.w.send(&[tab()]),
        [
            "a key Named(Tab) \"\"",
            "a text Unmark",
            "a lost",
            "b gained"
        ]
    );
    let rest = [
        t.continues(mark, "ka", start),
        t.continues(insert, "か", start),
    ];
    assert!(t.w.send(&rest).is_empty());
    assert_eq!(t.w.phases.ime_dead(), 2);
    let published = t.publish().unwrap();
    assert_eq!((published.seq, published.barrier), (t.seq, start));
    let x = t.fresh(insert, "x");
    t.w.send(&[x]);
    assert_eq!((t.text(t.a), t.text(t.b)), ("k".to_owned(), "x".to_owned()));
    assert_eq!(t.w.phases.body::<Field>(t.a).unwrap().buffer.marked(), None);
}

/// At a focus that takes no text, a typed character goes as its key, a
/// press then a release: Tab to the button, then Space presses it. A
/// composition, an untyped insert, a typed insert of more than one
/// character and a typed control character are dropped and counted.
#[test]
fn at_a_focus_that_takes_no_text_a_typed_character_is_its_key() {
    let mut t = Ime::new();
    t.w.send(&[tab(), tab()]);
    t.w.take();
    let space = t.typed(" ");
    let a = t.typed("a");
    assert_eq!(
        t.w.send(&[space, a]),
        [
            "button key Named(Space) \" \" @10 110",
            "button key Named(Space) \"\" @10 110",
            "button key Character('a') \"a\" @10 110",
            "button key Character('a') \"\" @10 110",
        ]
    );
    assert_eq!(t.w.phases.text_dropped(), 0);
    let dropped = [
        t.fresh(mark, "k"),
        t.fresh(insert, "a"),
        t.typed("ab"),
        t.typed("\t"),
    ];
    assert!(t.w.send(&dropped).is_empty());
    assert_eq!(t.w.phases.text_dropped(), 4);
    let published = t.publish().unwrap();
    assert_eq!(
        (published.owner, published.text, published.seq),
        (0, None, t.seq)
    );
}

/// A typed key's press and release carry the modifiers the host saw. A
/// press that unmounts the focus gets no release, and the focus falls back
/// to the nearest live `FOCUSABLE` ancestor, as after a real key's press.
#[test]
fn a_typed_key_is_pressed_then_released_unless_the_press_unmounts_it() {
    let mut t = Ime::new();
    let root = t.w.root();
    let dialog = As {
        flags: NodeFlags::FOCUSABLE | NodeFlags::KEYS,
        ..PLAIN
    };
    let dialog = t.w.add(root, "dialog", [300.0, 10.0, 100.0, 100.0], dialog);
    let close = {
        let body = Close {
            closes: false,
            log: Arc::clone(&t.w.log),
        };
        let spec = MountSpec {
            flags: NodeFlags::FOCUSABLE
                | NodeFlags::CLICK_FOCUS
                | NodeFlags::KEYS
                | NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(3))
        };
        let mut lease = t.w.phases.lease();
        let node = lease.mount(Some(dialog), At::End, spec, body).unwrap();
        lease
            .body_mut::<Pad>(dialog)
            .unwrap()
            .kids
            .push([10.0, 10.0]);
        node
    };
    t.w.frame();
    t.w.send(&[down(320.0, 30.0), up(320.0, 30.0)]);
    assert_eq!(t.w.phases.focused(), Some(close));
    t.w.take();
    let shifted = t.fresh(
        |text| TextInput::Insert {
            text,
            typed: Some(Modifiers::SHIFT),
            replace: None,
        },
        "A",
    );
    assert_eq!(
        t.w.send(&[shifted]),
        [
            "close press Character('A') \"A\" shift true",
            "close release Character('A') \"\" shift true",
        ]
    );
    t.w.phases.lease().body_mut::<Close>(close).unwrap().closes = true;
    let space = t.typed(" ");
    assert_eq!(
        t.w.send(&[space]),
        ["close press Named(Space) \" \" shift false"],
        "no release to a node the press unmounted"
    );
    assert_eq!(t.w.phases.keys_held().0, 0, "a typed key holds nothing");
    let n = t.typed("n");
    t.w.send(&[n]);
    assert_eq!(t.w.phases.focused(), Some(dialog), "the focus fell back");
    assert_eq!(t.w.phases.text_dropped(), 0);
}

/// `foreign` counts the changes to the owner's text the host did not send
/// as applied: a command, a click, an input the field changed, a focus
/// change. The host's own inputs, applied as sent, raise nothing.
#[test]
fn foreign_counts_what_the_host_did_not_send_as_applied() {
    let mut t = Ime::new();
    assert_eq!(t.publish(), None);
    let base = t.first.foreign;
    let ab = t.fresh(insert, "ab");
    let c = t.fresh(mark, "c");
    let start = t.seq;
    let rest = [
        t.continues(mark, "cd", start),
        t.continues(insert, "CD", start),
    ];
    t.w.send(&[ab, c, rest[0], rest[1]]);
    let published = t.publish().unwrap();
    assert_eq!(t.text(t.a), "abCD");
    assert_eq!(published.foreign, base, "applied as sent");
    let all = t.fresh(|_| TextInput::Command(TextCommand::SelectAll), "");
    t.w.send(&[all]);
    assert_eq!(t.publish().unwrap().foreign, base + 1, "a command");
    t.w.send(&[down(20.0, 20.0), up(20.0, 20.0)]);
    assert_eq!(t.publish().unwrap().foreign, base + 2, "a click");
    let doubles = field(&mut t.w, "c", [300.0, 10.0, 200.0, 30.0], true);
    t.w.frame();
    t.w.send(&[down(310.0, 20.0), up(310.0, 20.0)]);
    assert_eq!(t.w.phases.focused(), Some(doubles));
    assert_eq!(t.publish().unwrap().foreign, base + 3, "a focus change");
    let x = t.fresh(insert, "x");
    t.w.send(&[x]);
    assert_eq!(t.text(doubles), "xx");
    assert_eq!(
        t.publish().unwrap().foreign,
        base + 4,
        "an input the field changed"
    );
}

/// A program's edit that keeps the length, the selection and the marked
/// range ("TEMP" set to "LOAD") is foreign by the edit count, and the
/// lease that took the field's body asks it at the next take, with no
/// frame. A lease on another node asks nothing.
#[test]
fn a_programs_edit_of_the_same_length_is_foreign() {
    let mut t = Ime::new();
    let temp = t.fresh(insert, "TEMP");
    t.w.send(&[temp]);
    let before = t.publish().unwrap();
    assert_eq!(before.foreign, t.first.foreign, "applied as sent");
    let asks = t.w.phases.ime_asks();
    let _ = t.w.phases.lease().body_mut::<Field>(t.b);
    assert_eq!(t.w.phases.take_ime(), None, "another node");
    assert_eq!(t.w.phases.ime_asks(), asks);
    {
        let mut lease = t.w.phases.lease();
        let field = lease.body_mut::<Field>(t.a).unwrap();
        let _ = field.buffer.apply(Edit::SetText("LOAD"), &PlainLine);
        field.revision = field.revision.wrapping_add(1);
    }
    let after = t.w.phases.take_ime().expect("asked with no frame");
    assert_eq!(t.text(t.a), "LOAD");
    let text = after.text.unwrap();
    assert_eq!(
        (text.utf16_len, text.selected, text.marked),
        (4, Utf16Range::empty(4), None)
    );
    assert_eq!(after.foreign, before.foreign + 1, "the same length");
}

/// An insert with a range read against the core's `foreign` replaces the
/// range: press-and-hold's accent over the letter just typed, sent before
/// the letter's snapshot came back. One read before a change the host did
/// not see (a program's edit, whose ask is settled first) goes where an
/// insert with no range goes, the caret. Both predict their answers, so
/// neither raises `foreign`.
#[test]
fn a_replacement_range_counts_against_the_current_foreign() {
    let mut t = Ime::new();
    let foreign = t.first.foreign;
    let replace = |start, end| {
        Some(ImeReplace {
            range: Utf16Range::new(start, end),
            foreign,
        })
    };
    let letter = t.typed("ae");
    let accent = t.fresh(
        |text| TextInput::Insert {
            text,
            typed: None,
            replace: replace(1, 2),
        },
        "é",
    );
    t.w.send(&[letter, accent]);
    assert_eq!(t.text(t.a), "aé");
    assert_eq!(t.publish().unwrap().foreign, foreign, "predicted");
    {
        let mut lease = t.w.phases.lease();
        let field = lease.body_mut::<Field>(t.a).unwrap();
        let _ = field.buffer.apply(Edit::SetText("xyz"), &PlainLine);
        field.revision = field.revision.wrapping_add(1);
    }
    let stale = t.fresh(
        |text| TextInput::Insert {
            text,
            typed: None,
            replace: replace(0, 1),
        },
        "Q",
    );
    t.w.send(&[stale]);
    assert_eq!(t.text(t.a), "xyzQ", "at the caret, not over the x");
    assert_eq!(
        t.publish().unwrap().foreign,
        foreign + 1,
        "the program's edit"
    );
}

/// The barrier rises when the field unmarks itself: the core asks it
/// before the next text input, so a continuation in the same dispatch is
/// already dropped. A window blur unmarks a marked owner the
/// same way; with nothing marked it delivers nothing and keeps the
/// barrier. An unmark the field made earlier in the blur's dispatch is not
/// sent again, and counts as foreign.
#[test]
fn the_barrier_rises_at_an_unmark_the_ui_side_made() {
    let mut t = Ime::new();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    let escape = key(Key::Named(NamedKey::Escape));
    let ka = t.continues(mark, "ka", start);
    assert_eq!(
        t.w.send(&[k, escape, ka]),
        [marked("a", "k"), "a key Named(Escape) \"\"".to_owned()]
    );
    assert_eq!((t.w.phases.ime_dead(), t.text(t.a)), (1, "k".to_owned()));
    let published = t.publish().unwrap();
    assert_eq!(published.barrier, start);
    assert_eq!(published.text.and_then(|text| text.marked), None);

    let m = t.fresh(mark, "m");
    let start = t.seq;
    let blur = Input::Blur {
        stamp: stamp(),
        cause: BlurCause::Elsewhere,
    };
    let mn = t.continues(mark, "mn", start);
    assert_eq!(
        t.w.send(&[m, blur, mn]),
        [marked("a", "m"), "a text Unmark".to_owned()]
    );
    assert_eq!((t.w.phases.ime_dead(), t.text(t.a)), (2, "km".to_owned()));
    let published = t.publish().unwrap();
    assert_eq!((published.barrier, published.seq), (start, t.seq));
    let foreign = published.foreign;

    assert!(
        t.w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }])
        .is_empty()
    );
    assert_eq!(t.publish(), None, "nothing marked: no unmark, no change");
    let n = t.fresh(insert, "n");
    t.w.send(&[n]);
    let published = t.publish().unwrap();
    assert_eq!((published.barrier, published.foreign), (start, foreign));

    let late = t.fresh(mark, "p");
    let start = t.seq;
    t.w.send(&[late]);
    let foreign = t.publish().unwrap().foreign;
    let escape = key(Key::Named(NamedKey::Escape));
    assert_eq!(
        t.w.send(&[
            escape,
            Input::Blur {
                stamp: stamp(),
                cause: BlurCause::Elsewhere,
            }
        ]),
        ["a key Named(Escape) \"\"".to_owned()],
        "the field unmarked itself first: the blur has nothing to unmark"
    );
    let published = t.publish().unwrap();
    assert_eq!((published.barrier, published.foreign), (start, foreign + 1));
}

/// A text query that reads its props as another type stops a debug build,
/// as a cursor query does; a release build answers `None`.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "the text query read its props as")
)]
fn a_text_query_of_the_wrong_props_type_stops_a_debug_build() {
    let props = 5_u32;
    let cx = TextInputCx::new(Size::new(10.0, 10.0));
    assert_eq!(cx.with_props(&props).props::<String>(), None);
}

/// The owner is asked only on a trigger: steady frames, a pointer moving
/// over it, a frame that moved something off its path and its Semantics
/// ask nothing and publish nothing; another pass that ran it (its Place,
/// its Props), its Measure alone too, and a drag over it ask (and publish
/// only a change); moving it asks and publishes its new rects.
#[test]
fn the_owner_is_asked_only_on_a_trigger() {
    let mut t = Ime::new();
    let asks = t.w.phases.ime_asks();
    for _ in 0..4 {
        assert_eq!(t.publish(), None);
    }
    t.w.send(&[mv(20.0, 20.0), mv(30.0, 20.0)]);
    assert_eq!(t.publish(), None);
    let root = t.w.root();
    {
        let mut lease = t.w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[2] = [10.0, 150.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    assert_eq!(t.publish(), None, "the button moved");
    assert_eq!(t.w.phases.ime_asks(), asks, "idle: never asked");

    t.w.phases
        .lease()
        .dirty(t.a, LaneBits::from_bits(1 << PLACE));
    assert_eq!(t.publish(), None, "asked; the answer is the same");
    assert_eq!(t.w.phases.ime_asks(), asks + 1);
    t.w.phases
        .lease()
        .dirty(t.a, LaneBits::from_bits(1 << PROPS));
    assert_eq!(t.publish(), None, "its Props asks");
    assert_eq!(t.w.phases.ime_asks(), asks + 2);
    t.w.phases.set_semantics(true);
    assert_eq!(t.publish(), None);
    assert_eq!(t.w.phases.ime_asks(), asks + 2, "Semantics asks nothing");
    t.w.phases
        .lease()
        .dirty(t.a, LaneBits::from_bits(1 << MEASURE));
    assert_eq!(t.publish(), None, "its Measure kept its size");
    assert_eq!(t.w.phases.ime_asks(), asks + 3, "its Measure asks");

    t.w.send(&[down(20.0, 20.0)]);
    assert_eq!(t.publish(), None, "the down asks");
    let pressed = t.w.phases.ime_asks();
    t.w.send(&[mv(21.0, 20.0), mv(22.0, 20.0)]);
    assert_eq!(t.publish(), None);
    assert_eq!(
        t.w.phases.ime_asks(),
        pressed + 1,
        "moves with the button held may select, within the drag's slop too"
    );
    t.w.send(&[up(22.0, 20.0)]);
    let _ = t.publish();
    let asks = t.w.phases.ime_asks();

    {
        let mut lease = t.w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[0] = [40.0, 30.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    let published = t.publish().expect("it moved");
    let caret = published.text.unwrap().caret;
    assert_eq!(caret.origin, Point::new(40.0, 30.0), "window coordinates");
    assert_eq!(t.w.phases.ime_asks(), asks + 1);
}

/// Each pass but Semantics that runs the owner asks it, once: a pass that
/// runs only another node asks nothing, and one that runs both asks once.
/// Paint and Props run the two in both orders over the table; Build and
/// Place run them by depth and then node id, so there the owner, mounted
/// first, runs first both times. Build is seen by its stamp after the
/// frame; Place, Paint and Props by the owner their pass loaded.
#[test]
fn a_pass_asks_the_owner_only_when_it_runs_it() {
    let mut w = Win::new();
    let root = w.root();
    // A segment, so its Paint runs.
    let spec = MountSpec {
        flags: FIELD,
        ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec::default())
    };
    let a = field_with(&mut w, root, "a", [10.0, 10.0, 200.0, 30.0], false, spec);
    let b = field_with(&mut w, root, "b", [10.0, 60.0, 200.0, 30.0], false, spec);
    w.frame();
    w.send(&[down(20.0, 20.0), up(20.0, 20.0)]);
    assert_eq!(w.phases.focused(), Some(a));
    w.frame();
    assert!(w.phases.take_ime().is_some(), "the owner changed");
    // The nodes a frame's pass runs, dirtied in this order, and its asks.
    let runs: [(&[NodeId], u64); 4] = [(&[b], 0), (&[a], 1), (&[a, b], 1), (&[b, a], 1)];
    for lane in [BUILD, PLACE, PAINT, PROPS] {
        for (nodes, asked) in runs {
            let before = w.phases.ime_asks();
            {
                let mut lease = w.phases.lease();
                for &node in nodes {
                    lease.dirty(node, LaneBits::from_bits(1 << lane));
                }
            }
            w.frame();
            let _ = w.phases.take_ime();
            assert_eq!(
                w.phases.ime_asks(),
                before + asked,
                "lane {lane}, {nodes:?}"
            );
        }
    }
}

/// An event asks the owner only when it reaches it. A key the focus path
/// takes to it asks, as a press on it does: either may move its caret with
/// no lane dirtied (keys reach it through `deliver`, not the pointer
/// chain's loop). A wheel over the other field, which the chain's loop
/// takes to that field and the root, asks nothing; nor does a key with the
/// focus on the button, which takes no text.
#[test]
fn an_event_asks_the_owner_only_when_it_reaches_it() {
    let mut t = Ime::new();
    let asks = t.w.phases.ime_asks();
    t.w.send(&[key(Key::Named(NamedKey::ArrowLeft))]);
    assert_eq!(t.publish(), None, "the answer is the same");
    assert_eq!(t.w.phases.ime_asks(), asks + 1, "the key reached the owner");

    t.w.send(&[mv(20.0, 70.0), wheel(1.0)]);
    assert_eq!(t.publish(), None);
    assert_eq!(t.w.phases.ime_asks(), asks + 1, "the wheel reached \"b\"");

    t.w.send(&[tab(), tab()]);
    let _ = t.publish();
    assert_eq!(
        t.w.phases.focused(),
        Some(t.button),
        "the button took the focus"
    );
    let asks = t.w.phases.ime_asks();
    t.w.send(&[key(Key::Named(NamedKey::ArrowLeft))]);
    let _ = t.publish();
    assert_eq!(t.w.phases.ime_asks(), asks, "no owner: nothing asked");
}

/// Moving an ancestor of the owner, not the owner, asks it and publishes
/// its new rects in window coordinates.
#[test]
fn moving_the_owners_parent_publishes_its_new_rects() {
    let mut t = Ime::new();
    let root = t.w.root();
    let parent = t.w.add(root, "box", [300.0, 10.0, 200.0, 100.0], PLAIN);
    let c = field_in(&mut t.w, parent, "c", [10.0, 20.0, 100.0, 30.0], false);
    t.w.frame();
    t.w.send(&[down(320.0, 40.0), up(320.0, 40.0)]);
    assert_eq!(t.w.phases.focused(), Some(c));
    let caret = |published: ImeSnapshot| published.text.unwrap().caret.origin;
    let published = t.publish().expect("the owner changed");
    assert_eq!(caret(published), Point::new(310.0, 30.0));
    let asks = t.w.phases.ime_asks();
    {
        let mut lease = t.w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[3] = [320.0, 50.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    let published = t.publish().expect("its parent moved");
    assert_eq!(caret(published), Point::new(330.0, 70.0));
    assert_eq!(t.w.phases.ime_asks(), asks + 1);
}

/// A parent that scrolls its one child by `dy`, in Props, as a scroll view
/// does ([`PropsCx::set_child_offset`]): no layout move.
struct Scroller {
    dy: f32,
}

impl Body for Scroller {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            cx.measure(
                child,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
        }
        Size::new(200.0, 100.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 10.0, 20.0);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_child_offset(0.0, -self.dy);
    }
}

/// Scrolling the owner's parent, a child offset with no layout move,
/// publishes its new rects in window coordinates without asking it;
/// scrolling another parent publishes nothing.
#[test]
fn scrolling_the_owners_parent_publishes_its_new_rects() {
    let mut t = Ime::new();
    let root = t.w.root();
    let scroller = |t: &mut Ime, x: f32| {
        let mut lease = t.w.phases.lease();
        let spec = MountSpec::new(NodeKind::new(5));
        let node = lease.mount(Some(root), At::End, spec, Scroller { dy: 0.0 });
        lease.body_mut::<Pad>(root).unwrap().kids.push([x, 10.0]);
        node.unwrap()
    };
    let near = scroller(&mut t, 300.0);
    let far = scroller(&mut t, 600.0);
    let c = {
        let body = Field {
            name: "c",
            size: Size::new(100.0, 30.0),
            buffer: EditBuffer::new(true),
            doubles: false,
            revision: 0,
            secure: false,
            log: Arc::clone(&t.w.log),
        };
        let spec = MountSpec {
            flags: FIELD,
            ..MountSpec::new(NodeKind::new(2))
        };
        let mut lease = t.w.phases.lease();
        lease.mount(Some(near), At::End, spec, body).unwrap()
    };
    t.w.frame();
    t.w.send(&[down(320.0, 40.0), up(320.0, 40.0)]);
    assert_eq!(t.w.phases.focused(), Some(c));
    let caret = |published: ImeSnapshot| published.text.unwrap().caret.origin;
    let published = t.publish().expect("the owner changed");
    assert_eq!(caret(published), Point::new(310.0, 30.0));
    let asks = t.w.phases.ime_asks();
    let scroll = |t: &mut Ime, node: NodeId, dy: f32| {
        let mut lease = t.w.phases.lease();
        lease.body_mut::<Scroller>(node).unwrap().dy = dy;
        lease.dirty(node, LaneBits::from_bits(1 << PROPS));
    };
    scroll(&mut t, far, 40.0);
    assert_eq!(t.publish(), None, "another parent scrolled");
    scroll(&mut t, near, 40.0);
    let published = t.publish().expect("its parent scrolled");
    assert_eq!(caret(published), Point::new(310.0, -10.0));
    assert_eq!(t.publish(), None, "published once");
    assert_eq!(
        t.w.phases.ime_asks(),
        asks,
        "its answer is its own: not asked"
    );
}

/// An owner the core finds at a text input (here the focus's flag set
/// again, with no take between) ends only the compositions before that
/// input: one the input starts goes on.
#[test]
fn a_composition_started_at_a_new_owner_goes_on() {
    let mut t = Ime::new();
    let mut no_text = FIELD;
    no_text.remove(NodeFlags::TEXT_INPUT);
    t.w.phases.lease().set_flags(t.a, no_text).unwrap();
    assert_eq!(t.publish().map(|published| published.owner), Some(0));
    t.w.phases.lease().set_flags(t.a, FIELD).unwrap();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    let ka = t.continues(mark, "ka", start);
    assert_eq!(t.w.send(&[k, ka]), [marked("a", "k"), marked("a", "ka")]);
    assert_eq!(t.w.phases.ime_dead(), 0);
    assert_eq!(t.text(t.a), "ka");
}

/// A node that takes no focus and, on a down, unmarks the field `target`
/// through its lease.
struct Unmarker {
    target: NodeId,
}

impl Body for Unmarker {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(50.0, 30.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if !matches!(event, Event::Down { .. }) {
            return Handled::No;
        }
        let field = cx.lease().body_mut::<Field>(self.target).unwrap();
        let _ = field.buffer.apply(Edit::Unmark, &PlainLine);
        Handled::Yes
    }
}

/// An unmark that never reached the field ends its composition too: a
/// click on another node whose handler unmarks it, in the same dispatch as
/// the composition's next input, and a program's edit between dispatches.
/// The core asks a marked field before each text input, so the rest is
/// dropped.
#[test]
fn an_unmark_by_another_node_or_a_lease_drops_the_rest() {
    let mut t = Ime::new();
    let root = t.w.root();
    let a = t.a;
    {
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(3))
        };
        let mut lease = t.w.phases.lease();
        let body = Unmarker { target: a };
        lease.mount(Some(root), At::End, spec, body).unwrap();
        lease
            .body_mut::<Pad>(root)
            .unwrap()
            .kids
            .push([300.0, 10.0]);
    }
    t.w.frame();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    t.w.send(&[k]);
    let _ = t.publish();
    let ka = t.continues(mark, "ka", start);
    t.w.send(&[down(310.0, 20.0), up(310.0, 20.0), ka]);
    assert_eq!(t.w.phases.focused(), Some(a), "the click took no focus");
    assert_eq!((t.w.phases.ime_dead(), t.text(a)), (1, "k".to_owned()));

    let x = t.fresh(mark, "x");
    let start = t.seq;
    t.w.send(&[x]);
    let _ = t.publish();
    {
        let mut lease = t.w.phases.lease();
        let field = lease.body_mut::<Field>(a).unwrap();
        let _ = field.buffer.apply(Edit::Unmark, &PlainLine);
    }
    let xy = t.continues(mark, "xy", start);
    t.w.send(&[xy]);
    assert_eq!((t.w.phases.ime_dead(), t.text(a)), (2, "kx".to_owned()));
}

/// A node that takes no focus and, on a down, unmounts the field `target`
/// and mounts a new field, "c", which takes its freed slot.
struct Replacer {
    target: NodeId,
    mounted: Option<NodeId>,
    log: super::dispatch_tests::Log,
}

impl Body for Replacer {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(50.0, 30.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if !matches!(event, Event::Down { .. }) {
            return Handled::No;
        }
        let lease = cx.lease();
        let root = lease.root();
        lease.unmount(self.target).unwrap();
        let body = Field {
            name: "c",
            size: Size::new(100.0, 30.0),
            buffer: EditBuffer::new(true),
            doubles: false,
            revision: 0,
            secure: false,
            log: Arc::clone(&self.log),
        };
        let spec = MountSpec {
            flags: FIELD,
            ..MountSpec::new(NodeKind::new(2))
        };
        self.mounted = Some(lease.mount(Some(root), At::End, spec, body).unwrap());
        Handled::Yes
    }
}

/// A marked owner unmounted by another node's handler, its slot taken at
/// once by a new field, ends the composition: the next text input finds
/// the owner gone, the barrier drops the rest, and the new field in the
/// old slot is never asked or sent the text.
#[test]
fn a_marked_owner_unmounted_and_its_slot_reused_drops_the_rest() {
    let mut t = Ime::new();
    let root = t.w.root();
    let a = t.a;
    let replacer = {
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(3))
        };
        let body = Replacer {
            target: a,
            mounted: None,
            log: Arc::clone(&t.w.log),
        };
        let mut lease = t.w.phases.lease();
        let node = lease.mount(Some(root), At::End, spec, body).unwrap();
        lease
            .body_mut::<Pad>(root)
            .unwrap()
            .kids
            .push([300.0, 10.0]);
        node
    };
    t.w.frame();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    t.w.send(&[k]);
    let _ = t.publish();
    t.w.take();
    let ka = t.continues(mark, "ka", start);
    let log = t.w.send(&[down(310.0, 20.0), up(310.0, 20.0), ka]);
    let c = t.w.phases.body::<Replacer>(replacer).unwrap().mounted;
    assert_eq!(c.map(NodeId::index), Some(a.index()), "c took a's slot");
    assert!(!log.iter().any(|line| line.starts_with("c ")), "{log:?}");
    assert_eq!(t.w.phases.ime_dead(), 1);
    let published = t.publish().unwrap();
    assert_eq!((published.owner, published.barrier), (0, start));
}

/// A reconcile's field: it answers the text query with its props as its
/// length and caret, and its Paint reads them, as a field that draws them.
struct BoundField;

impl Body for BoundField {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(100.0, 30.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let _ = rd.props::<u32>();
    }

    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        let len = *cx.props::<u32>()?;
        let caret = Rect::new(Point::new(0.0, 0.0), Size::new(1.0, cx.size().height));
        Some(ImeSnapshotLocal {
            utf16_len: len,
            selected: Utf16Range::empty(len),
            ..ImeSnapshotLocal::empty(caret)
        })
    }
}

/// A parent that binds one [`BoundField`] to `len`.
struct Binder {
    len: u32,
}

impl Body for Binder {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        // A segment, so its Paint runs and reads the props.
        let spec = MountSpec {
            flags: FIELD,
            ..MountSpec::new(NodeKind::new(4)).segment(SegmentSpec::default())
        };
        let len = self.len;
        cx.children(|kids| {
            kids.child_with(0, spec, len, || BoundField).unwrap();
        });
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            cx.measure(
                child,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
        }
        Size::new(100.0, 30.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, 0.0);
        }
    }
}

/// A reconcile's field answers the text query from the props it is bound
/// to, and a rebind to other props, which re-runs the Paint that read
/// them, asks it again and publishes the new answer.
#[test]
fn a_reconciled_field_answers_from_its_props_and_a_rebind_asks_again() {
    let mut t = Ime::new();
    let root = t.w.root();
    let binder = {
        let spec = MountSpec::new(NodeKind::new(3));
        let mut lease = t.w.phases.lease();
        let node = lease.mount(Some(root), At::End, spec, Binder { len: 3 });
        lease
            .body_mut::<Pad>(root)
            .unwrap()
            .kids
            .push([300.0, 10.0]);
        node.unwrap()
    };
    t.w.frame();
    t.w.send(&[down(310.0, 20.0), up(310.0, 20.0)]);
    let field =
        t.w.phases
            .focused()
            .expect("the click focused the bound field");
    assert_ne!(field, t.a);
    let len = |published: Option<ImeSnapshot>| published.and_then(|s| s.text).map(|s| s.utf16_len);
    assert_eq!(len(t.publish()), Some(3));
    {
        let mut lease = t.w.phases.lease();
        lease.body_mut::<Binder>(binder).unwrap().len = 5;
        lease.dirty(binder, LaneBits::from_bits(1 << BUILD));
    }
    assert_eq!(len(t.publish()), Some(5), "the rebind asked it again");
}

/// A command that moves a marked field's caret ends its composition there:
/// the core asks the field before the next text input of the same dispatch, so
/// the composition's later input is dropped, not typed after the caret.
#[test]
fn a_command_that_ends_the_composition_drops_its_rest() {
    let mut t = Ime::new();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    let left = TextCommand::Move {
        dir: EditDirection::Left,
        unit: EditUnit::Grapheme,
        extend: false,
    };
    let command = t.fresh(|_| TextInput::Command(left), "");
    let ka = t.continues(mark, "ka", start);
    assert_eq!(
        t.w.send(&[k, command, ka]),
        [marked("a", "k"), format!("a text Command({left:?})")]
    );
    assert_eq!((t.w.phases.ime_dead(), t.text(t.a)), (1, "k".to_owned()));
    assert_eq!(t.publish().unwrap().barrier, t.seq - 1);
}

/// A menu's command, as the host sends it.
fn menu(command: Command) -> Input {
    Input::Command {
        command,
        text: crate::input::Text::EMPTY,
        seen: 0,
        repeat: false,
        stamp: stamp(),
    }
}

/// A menu's Select All while the owner is marked: the owner gets the text
/// command, as from its Command-A key, with no number of its own, so the
/// barrier never drops it. The owner's edit ends the composition, which
/// the next publish shows with no text input after it: the barrier rises
/// to the last text input, and the change the core did not predict raises
/// `foreign`. The composition's rest is then dropped, and a new one lives.
#[test]
fn a_menus_select_all_ends_the_composition_and_drops_its_rest() {
    let mut t = Ime::new();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    t.w.send(&[k]);
    let foreign = t.publish().unwrap().foreign;
    let all = menu(Command::SelectAll);
    assert_eq!(t.w.send(&[all]), ["a text Command(SelectAll)".to_owned()]);
    assert!(!t.w.phases.take_beep(), "the owner handled it");
    let published = t.publish().unwrap();
    assert_eq!((published.barrier, published.seq), (start, t.seq));
    assert_eq!(published.foreign, foreign.wrapping_add(1));
    assert_eq!(published.text.and_then(|text| text.marked), None);
    let ka = t.continues(mark, "ka", start);
    assert!(t.w.send(&[ka]).is_empty());
    assert_eq!((t.w.phases.ime_dead(), t.text(t.a)), (1, "k".to_owned()));
    let x = t.fresh(mark, "x");
    assert_eq!(t.w.send(&[x]), [marked("a", "x")], "a new composition");
    assert_eq!((t.w.phases.ime_dead(), t.text(t.a)), (1, "x".to_owned()));
}

/// The same with the composition's rest in the same dispatch, no publish
/// between: the rest's own question to the marked owner sees the mark
/// gone, and the rest is dropped.
#[test]
fn a_menus_select_all_drops_the_rest_of_the_same_dispatch() {
    let mut t = Ime::new();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    let ka = t.continues(mark, "ka", start);
    assert_eq!(
        t.w.send(&[k, menu(Command::SelectAll), ka]),
        [marked("a", "k"), "a text Command(SelectAll)".to_owned()]
    );
    assert_eq!((t.w.phases.ime_dead(), t.text(t.a)), (1, "k".to_owned()));
    assert_eq!(t.publish().unwrap().barrier, t.seq - 1);
}

/// At an owner with nothing marked, a menu's Select All changes the
/// selection the core did not predict: `foreign` rises, so a replacement
/// range the host read before it is refused.
#[test]
fn a_menus_select_all_at_an_unmarked_owner_is_foreign() {
    let mut t = Ime::new();
    let ab = t.fresh(insert, "ab");
    t.w.send(&[ab]);
    let before = t.publish().unwrap();
    t.w.send(&[menu(Command::SelectAll)]);
    let after = t.publish().unwrap();
    assert_eq!(after.foreign, before.foreign.wrapping_add(1));
    let selected = after.text.map(|text| text.selected);
    assert_eq!(selected, Some(Utf16Range { start: 0, end: 2 }));
    assert_eq!(after.barrier, before.barrier, "nothing was marked");
}

/// Any other command that reaches the owner and ends its composition (an
/// Undo, once a field keeps a history) is seen by the next question, as a
/// key's change is: the barrier rises and the composition's rest is
/// dropped.
#[test]
fn a_menu_command_that_ends_the_composition_is_seen() {
    let mut t = Ime::new();
    let k = t.fresh(mark, "k");
    let start = t.seq;
    t.w.send(&[k]);
    t.publish().unwrap();
    assert_eq!(t.w.send(&[menu(Command::Undo)]), ["a command Undo"]);
    assert!(!t.w.phases.take_beep());
    let published = t.publish().unwrap();
    assert_eq!(published.barrier, t.seq);
    assert_eq!(published.text.and_then(|text| text.marked), None);
    let ka = t.continues(mark, "ka", start);
    assert!(t.w.send(&[ka]).is_empty());
    assert_eq!(t.w.phases.ime_dead(), 1);
}

/// The text state lives boxed in the input state, its owner inline
/// beside it: pinned, so the box grows only on purpose and `Phases` keeps
/// only the pointer to it. The clipboard's kept write
/// (`Option<Arc<str>>`, 16 B) and the write count (4 B) replaced the 24 B
/// `Option<String>`, so the size stays 600 B and `Phases` does not grow.
#[test]
fn the_boxed_text_state_keeps_its_size() {
    assert_eq!(size_of::<super::dispatch::ImeState>(), 600);
    assert_eq!(
        size_of::<Box<super::dispatch::ImeState>>(),
        size_of::<usize>()
    );
}

/// A password field publishes the `Password` mode, and its text never
/// leaves the UI thread: the core hides the window's units behind bullets
/// as it gets the answer, keeping its length; the field itself keeps the
/// text it was sent.
#[test]
fn a_password_fields_text_stays_on_the_ui_thread() {
    let mut t = Ime::new();
    assert_eq!(t.first.mode(), ImeMode::Text, "a plain field");
    t.w.phases.lease().body_mut::<Field>(t.b).unwrap().secure = true;
    t.w.send(&[down(20.0, 70.0), up(20.0, 70.0)]);
    let typed = [t.typed("p"), t.typed("w")];
    t.w.send(&typed);
    assert_eq!(t.text(t.b), "pw", "the field has its text");
    let published = t.publish().expect("the owner changed");
    assert_eq!(published.mode(), ImeMode::Password);
    let answer = published.text.expect("answered");
    assert_eq!(
        (answer.utf16_len, answer.window()),
        (2, &[ImeSnapshotLocal::BULLET; 2][..])
    );
    assert!(
        answer
            .window
            .iter()
            .all(|&unit| unit == ImeSnapshotLocal::BULLET),
        "nothing past it either"
    );
    t.w.send(&[down(20.0, 20.0), up(20.0, 20.0)]);
    let back = t.publish().expect("the owner changed");
    assert_eq!(back.mode(), ImeMode::Text, "back to the plain field");
}
