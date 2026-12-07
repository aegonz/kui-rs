//! A menu's commands ([`Input::Command`]): the key route, a `KEYS`
//! captor first, Select All as the text command at a focus that takes
//! text and on up when it passes, the focus a handler takes, the beep a
//! command nothing handles owes (not for a repeat), a Paste's text, the
//! clipboard and beep a node asks of the host, and a Paste that never
//! overtakes the window's own clipboard write.

use std::sync::Arc;

use super::dispatch_tests::{As, Log, PLAIN, Pad, Win, down, mv, stamp, up};
use super::*;
use crate::input::{Command, CommandId, Input, Pending, Text};

const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const CLICK_FOCUS: NodeFlags = NodeFlags::CLICK_FOCUS;
const KEYS: NodeFlags = NodeFlags::KEYS;
const POINTER: NodeFlags = NodeFlags::POINTER;

fn how(flags: NodeFlags, handles: bool) -> As {
    As {
        flags,
        handles,
        ..PLAIN
    }
}

/// A field: it takes pointer-down focus and pointer input, and handles nothing.
fn field() -> As {
    how(FOCUSABLE | CLICK_FOCUS | POINTER, false)
}

fn click(w: &mut Win, x: f32, y: f32) -> Vec<String> {
    w.send(&[down(x, y), up(x, y)])
}

/// `command`, as the host sends it.
fn command(command: Command) -> Input {
    Input::Command {
        command,
        text: Text::EMPTY,
        seen: 0,
        repeat: false,
        stamp: stamp(),
    }
}

/// `command`'s repeat, as a held chord sends it.
fn repeated(command: Command) -> Input {
    Input::Command {
        command,
        text: Text::EMPTY,
        seen: 0,
        repeat: true,
        stamp: stamp(),
    }
}

/// A command goes where a key goes: to the focused node, then up its
/// ancestors with `KEYS` (one without is passed) until one handles it,
/// each at its origin. While nothing has the focus, the last root with
/// `KEYS` takes it, so a modal root takes the commands meant for the
/// field below it. One nothing handles owes one beep, however many there
/// were, and one a node handles owes none.
#[test]
fn a_command_goes_where_a_key_goes_and_one_nothing_handles_beeps() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let panel = w.add(
        root,
        "panel",
        [100.0, 100.0, 500.0, 500.0],
        how(KEYS, false),
    );
    let group = w.add(panel, "group", [10.0, 10.0, 300.0, 300.0], PLAIN);
    w.add(group, "field", [20.0, 20.0, 100.0, 30.0], field());
    w.frame();
    click(&mut w, 140.0, 140.0);
    assert!(!w.phases.take_beep(), "the control: nothing owed yet");
    let undo = |at: &str, name: &str| format!("{name} command Undo @{at}");
    assert_eq!(
        w.send(&[command(Command::Undo)]),
        [
            undo("130 130", "field"),
            undo("100 100", "panel"),
            undo("0 0", "root")
        ]
    );
    assert!(w.phases.take_beep(), "nothing handled it");
    let app = command(Command::App(CommandId(7)));
    w.send(&[app, app]);
    assert!(w.phases.take_beep(), "nothing handled them");
    assert!(!w.phases.take_beep(), "one beep, taken");
    w.phases.lease().body_mut::<Pad>(panel).unwrap().handles = true;
    assert_eq!(
        w.send(&[command(Command::Undo)]),
        [undo("130 130", "field"), undo("100 100", "panel")]
    );
    assert!(!w.phases.take_beep(), "the panel handled it");

    let modal = w.add_root("modal", how(KEYS | POINTER, true));
    w.phases.lease().focus(None);
    w.frame();
    w.take();
    assert_eq!(
        w.send(&[command(Command::Undo)]),
        ["field lost @130 130".to_owned(), undo("0 0", "modal")],
        "with no focus, the last root with KEYS"
    );
    assert!(!w.phases.take_beep());
    w.phases.lease().body_mut::<Pad>(modal).unwrap().handles = false;
    w.send(&[command(Command::Undo)]);
    assert!(
        w.phases.take_beep(),
        "the modal passed it, and nothing is under it"
    );
}

/// A grip that captured the pointer and takes keys hears a command before
/// the focus, as it hears a key: one it handles stops there, one it
/// passes goes on to the field. A captor without `KEYS` hears none.
#[test]
fn a_keys_captor_hears_a_command_before_the_focus() {
    for keys in [true, false] {
        let mut w = Win::new();
        let root = w.root();
        let field = w.add(root, "field", [0.0, 0.0, 100.0, 30.0], field());
        let flags = if keys { KEYS | POINTER } else { POINTER };
        let grip = w.add(root, "grip", [200.0, 200.0, 50.0, 50.0], how(flags, false));
        {
            let mut lease = w.phases.lease();
            let pad = lease.body_mut::<Pad>(grip).unwrap();
            pad.drags = true;
            pad.only = "command Undo";
        }
        w.frame();
        click(&mut w, 10.0, 10.0);
        w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
        assert_eq!(
            (w.phases.focused(), w.phases.captor()),
            (Some(field), Some(grip)),
            "keys: {keys}"
        );
        let (undo, redo) = (
            w.send(&[command(Command::Undo)]),
            w.send(&[command(Command::Redo)]),
        );
        if keys {
            assert_eq!(undo, ["grip command Undo @200 200"]);
            assert_eq!(
                redo,
                ["grip command Redo @200 200", "field command Redo @0 0"]
            );
        } else {
            assert_eq!(undo, ["field command Undo @0 0"]);
            assert_eq!(redo, ["field command Redo @0 0"]);
        }
    }
}

/// Select All reaches a focus that takes text as the text command, and
/// one the field does not handle goes on up as the command, as its
/// Command-A key does: the panel around it hears it, and nothing beeps
/// until the panel passes it too. Any other command reaches the field as
/// the command and goes on up. A focus that takes no text gets Select All
/// as the command.
#[test]
fn select_all_reaches_a_text_focus_as_its_text_command() {
    for text in [true, false] {
        let mut w = Win::new();
        let root = w.root();
        let panel = w.add(root, "panel", [100.0, 100.0, 400.0, 200.0], how(KEYS, true));
        let flags = if text {
            field().flags | NodeFlags::TEXT_INPUT
        } else {
            field().flags
        };
        w.add(panel, "field", [10.0, 20.0, 200.0, 30.0], how(flags, false));
        w.frame();
        click(&mut w, 120.0, 130.0);
        let at_field = if text {
            "field text Command(SelectAll) @110 120"
        } else {
            "field command SelectAll @110 120"
        };
        let all = [at_field, "panel command SelectAll @100 100"];
        assert_eq!(w.send(&[command(Command::SelectAll)]), all, "text: {text}");
        assert!(!w.phases.take_beep(), "the panel handled it");
        assert_eq!(
            w.send(&[command(Command::Undo)]),
            ["field command Undo @110 120", "panel command Undo @100 100"],
            "text: {text}"
        );
        w.phases.lease().body_mut::<Pad>(panel).unwrap().handles = false;
        assert_eq!(w.send(&[command(Command::SelectAll)]), all);
        assert!(w.phases.take_beep(), "nothing handled it");
        assert_eq!(w.phases.text_dropped(), 0);
    }
}

/// A text focus that passes Select All sends it on as the key route does:
/// past an ancestor without `KEYS` (which would handle it), and past the
/// `KEYS` captor around it that heard it first, to the next ancestor with
/// `KEYS`.
#[test]
fn select_all_a_text_focus_passes_goes_on_past_the_captor() {
    let mut w = Win::new();
    let root = w.root();
    {
        let mut lease = w.phases.lease();
        lease.set_flags(root, KEYS).unwrap();
        lease.body_mut::<Pad>(root).unwrap().handles = true;
    }
    let panel = w.add(
        root,
        "panel",
        [0.0, 0.0, 400.0, 300.0],
        how(KEYS | POINTER, false),
    );
    w.phases.lease().body_mut::<Pad>(panel).unwrap().drags = true;
    let group = w.add(
        panel,
        "group",
        [10.0, 10.0, 300.0, 200.0],
        how(NodeFlags::NONE, true),
    );
    let text = field().flags | NodeFlags::TEXT_INPUT;
    let field = w.add(group, "field", [10.0, 10.0, 100.0, 30.0], how(text, false));
    w.frame();
    click(&mut w, 25.0, 25.0);
    w.send(&[down(300.0, 250.0), mv(330.0, 250.0)]);
    assert_eq!(
        (w.phases.focused(), w.phases.captor()),
        (Some(field), Some(panel))
    );
    assert_eq!(
        w.send(&[command(Command::SelectAll)]),
        [
            "panel command SelectAll @0 0",
            "field text Command(SelectAll) @20 20",
            "root command SelectAll @0 0"
        ]
    );
    assert!(!w.phases.take_beep());
}

/// At a focus that takes text, a `KEYS` captor that is not the focus hears
/// Select All as the command first; one that passes it lets the field
/// have the text command, and one that handles it keeps it. A field that
/// captured the pointer itself (a drag that selects) hears only the text
/// command.
#[test]
fn a_keys_captor_hears_select_all_before_a_text_focus() {
    for grip_takes in [false, true] {
        let mut w = Win::new();
        let root = w.root();
        let text = field().flags | NodeFlags::TEXT_INPUT;
        let field = w.add(root, "field", [0.0, 0.0, 100.0, 30.0], how(text, true));
        let grip = w.add(
            root,
            "grip",
            [200.0, 200.0, 50.0, 50.0],
            how(KEYS | POINTER, false),
        );
        {
            let mut lease = w.phases.lease();
            let pad = lease.body_mut::<Pad>(grip).unwrap();
            pad.drags = true;
            pad.only = if grip_takes {
                "command SelectAll"
            } else {
                "nothing"
            };
        }
        w.frame();
        click(&mut w, 10.0, 10.0);
        w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
        assert_eq!(
            (w.phases.focused(), w.phases.captor()),
            (Some(field), Some(grip))
        );
        let log = w.send(&[command(Command::SelectAll)]);
        if grip_takes {
            assert_eq!(log, ["grip command SelectAll @200 200"]);
        } else {
            assert_eq!(
                log,
                [
                    "grip command SelectAll @200 200",
                    "field text Command(SelectAll) @0 0"
                ]
            );
        }
        assert!(!w.phases.take_beep(), "grip takes: {grip_takes}");
    }
    let mut w = Win::new();
    let root = w.root();
    let text = field().flags | NodeFlags::TEXT_INPUT | KEYS;
    let field = w.add(root, "field", [0.0, 0.0, 100.0, 30.0], how(text, true));
    w.phases.lease().body_mut::<Pad>(field).unwrap().captures_on = "down";
    w.frame();
    w.send(&[down(10.0, 10.0)]);
    assert_eq!(
        (w.phases.focused(), w.phases.captor()),
        (Some(field), Some(field))
    );
    assert_eq!(
        w.send(&[command(Command::SelectAll)]),
        ["field text Command(SelectAll) @0 0"]
    );
}

/// A captor without `KEYS` hears no Select All, and the text focus gets
/// the text command. A `KEYS` captor whose handler unmounts the text focus
/// and passes Select All on leaves the rest of the key route to hear it as
/// the command, as at a focus that takes no text: the panel around the
/// field handles it, and nothing beeps. Either way the route reads the
/// path the focus has when the command comes, after the panel moved.
#[test]
fn select_all_past_a_captor_without_keys_or_one_that_takes_the_text_away() {
    for keys in [false, true] {
        let mut w = Win::new();
        let root = w.root();
        let panel = w.add(root, "panel", [0.0, 0.0, 150.0, 100.0], how(KEYS, true));
        let text = field().flags | NodeFlags::TEXT_INPUT;
        let field = w.add(panel, "field", [10.0, 10.0, 100.0, 30.0], how(text, true));
        let flags = if keys { KEYS | POINTER } else { POINTER };
        let grip = w.add(root, "grip", [200.0, 200.0, 50.0, 50.0], how(flags, false));
        {
            let mut lease = w.phases.lease();
            let pad = lease.body_mut::<Pad>(grip).unwrap();
            pad.drags = true;
            pad.unmounts_on = ("command SelectAll", Some(field));
        }
        w.frame();
        click(&mut w, 20.0, 20.0);
        w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
        assert_eq!(
            (w.phases.focused(), w.phases.captor()),
            (Some(field), Some(grip))
        );
        {
            let mut lease = w.phases.lease();
            lease.body_mut::<Pad>(root).unwrap().kids[0] = [5.0, 5.0];
            lease.dirty(root, LaneBits::from_bits(1 << PLACE));
        }
        w.frame();
        let log = w.send(&[command(Command::SelectAll)]);
        if keys {
            assert_eq!(
                log,
                [
                    "grip command SelectAll @200 200",
                    "panel command SelectAll @5 5"
                ]
            );
        } else {
            assert_eq!(log, ["field text Command(SelectAll) @15 15"]);
        }
        assert!(!w.phases.take_beep(), "keys: {keys}");
    }
}

/// A command leaves the key modality alone: a click in the menu is not a
/// key, so a program's focus after it stays hidden, as the pointer left
/// it. A focus a command's handler takes is the keyboard's all the same,
/// and shows the ring, as one a key's handler takes.
#[test]
fn a_focus_a_commands_handler_takes_shows_the_ring() {
    let mut w = Win::new();
    let root = w.root();
    let field = w.add(root, "field", [0.0, 0.0, 100.0, 30.0], field());
    {
        let mut lease = w.phases.lease();
        lease.set_flags(root, KEYS | FOCUSABLE).unwrap();
        let pad = lease.body_mut::<Pad>(root).unwrap();
        pad.handles = true;
        pad.asks_on = "command App";
    }
    w.frame();
    click(&mut w, 10.0, 10.0);
    w.take();
    let app = Command::App(CommandId(1));
    assert_eq!(
        Win::only(&w.send(&[command(app)]), "gained"),
        ["root gained Keyboard visible @0 0"]
    );
    assert_eq!(w.phases.focused(), Some(root));
    w.phases.lease().focus(Some(field));
    assert_eq!(
        Win::only(&w.send(&[]), "gained"),
        ["field gained Program hidden @0 0"],
        "the modality is the pointer's still"
    );
}

/// A command is the user's activity.
#[test]
fn a_command_is_user_activity() {
    assert!(command(Command::Paste).is_user_activity());
}

/// A press the host's menu took ([`Input::MenuTook`]) reaches no node, the
/// focus and a root with `KEYS` included, and owes no beep, where the
/// command its item sent before it goes along the key route. It is the
/// user's activity, as the command is.
#[test]
fn a_press_the_menu_took_reaches_no_node() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    w.add(root, "field", [20.0, 20.0, 100.0, 30.0], field());
    w.frame();
    let took = Input::MenuTook { stamp: stamp() };
    assert_eq!(w.phases.last_user_input(), None, "the control: none yet");
    assert!(w.send(&[took]).is_empty(), "no focus: the root hears none");
    assert_eq!(w.phases.last_user_input(), Some(w.now), "the user's");
    click(&mut w, 30.0, 30.0);
    assert_eq!(
        w.send(&[command(Command::Undo), took]),
        ["field command Undo @20 20", "root command Undo @0 0"],
        "the control: the command goes along the key route"
    );
    assert!(w.phases.take_beep(), "the command's: nothing handled it");
    assert!(w.send(&[took, took]).is_empty(), "the focus hears none");
    assert!(!w.phases.take_beep(), "and none owes a beep");
}

/// A Paste, with `text` in the queue's arena as the host's sends it: from
/// a host that took every clipboard write the window handed over.
fn paste(w: &mut Win, text: &str) -> Input {
    let seen = w.phases.clipboard_writes();
    paste_seen(w, text, seen)
}

/// A Paste of `text` whose host had taken the window's clipboard writes
/// up to number `seen` when it read the pasteboard.
fn paste_seen(w: &mut Win, text: &str, seen: u32) -> Input {
    Input::Command {
        command: Command::Paste,
        text: w.pending.text(text),
        seen,
        repeat: false,
        stamp: stamp(),
    }
}

/// A Paste carries its text along the key route, to the focus and up its
/// ancestors with `KEYS`, each hearing the same text, line breaks and all;
/// a command sent after it in the same batch carries none. A paste longer
/// than the queue's text room grows it once, and the next one as long
/// does not.
#[test]
fn a_paste_carries_its_text_along_the_key_route() {
    let mut w = Win::new();
    let root = w.root();
    let panel = w.add(root, "panel", [100.0, 100.0, 400.0, 200.0], how(KEYS, true));
    w.add(panel, "field", [10.0, 20.0, 200.0, 30.0], field());
    w.frame();
    click(&mut w, 120.0, 130.0);
    let pasted = paste(&mut w, "a\nb");
    assert_eq!(
        w.send(&[pasted, command(Command::Undo)]),
        [
            r#"field command Paste "a\nb" @110 120"#,
            r#"panel command Paste "a\nb" @100 100"#,
            "field command Undo @110 120",
            "panel command Undo @100 100",
        ]
    );
    assert!(!w.phases.take_beep(), "the panel handled both");
    let over = "x".repeat(Pending::TEXT + 1);
    let grown = w.pending.growths();
    for _ in 0..2 {
        let pasted = paste(&mut w, &over);
        let log = w.send(&[pasted]);
        assert_eq!(log.len(), 2, "the field and the panel heard it");
        assert!(log[0].contains(&over), "the whole text: {}", log[0].len());
    }
    assert_eq!(w.pending.growths(), grown + 1, "grown once, then kept");
}

/// A field that owns the clipboard's commands: a Copy puts its `text` on
/// the clipboard (with no text, it has nothing to copy and asks for the
/// beep, writing nothing), a Paste with text keeps it, and a Paste with
/// nothing in it, which it cannot do, asks for the beep; it handles each,
/// so none goes on to its ancestors. A press on it writes `click`, when
/// set, as a link's "copy address" would.
struct Clip {
    text: &'static str,
    click: Option<&'static str>,
    pasted: Log,
}

impl Body for Clip {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(100.0, 100.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::Command {
                command: Command::Copy,
                ..
            } if self.text.is_empty() => cx.lease().beep(),
            Event::Command {
                command: Command::Copy,
                ..
            } => cx.lease().write_clipboard(self.text),
            Event::Command {
                command: Command::Paste,
                text: "",
                ..
            } => cx.lease().beep(),
            Event::Command {
                command: Command::Paste,
                text,
                ..
            } => self.pasted.lock().unwrap().push(text.to_owned()),
            Event::Down { .. } => match self.click {
                Some(text) => cx.lease().write_clipboard(text),
                None => return Handled::No,
            },
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

/// A window whose root takes keys, with a [`Clip`] copying `text` (and
/// writing `click` when pressed) over its whole first 100 x 100 points,
/// focused; its pastes' log.
fn clip_window(text: &'static str, click: Option<&'static str>) -> (Win, NodeId, Log) {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let pasted = Log::default();
    let clip = {
        let mut lease = w.phases.lease();
        let spec = MountSpec {
            flags: FOCUSABLE | POINTER,
            ..MountSpec::new(NodeKind::new(2))
        };
        let clip = Clip {
            text,
            click,
            pasted: Arc::clone(&pasted),
        };
        let node = lease.mount(Some(root), At::End, spec, clip).unwrap();
        lease.body_mut::<Pad>(root).unwrap().kids.push([0.0, 0.0]);
        lease.focus(Some(node));
        node
    };
    w.frame();
    // A lease's focus is taken before the next input.
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(clip));
    (w, clip, pasted)
}

/// The text each Paste delivered, taken from `log`.
fn pastes(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().unwrap())
}

/// A node's Copy reaches the host as the clipboard's text, the last write
/// before a take winning, and is taken once; a node's ask for the beep
/// reaches it as one beep, and a command the node handles goes no further
/// (the root, which takes keys, hears none of them). With no write since
/// the last take there is no text, and a Paste the node takes asks for no
/// beep.
#[test]
fn a_node_writes_the_clipboard_and_asks_for_the_beep() {
    let (mut w, _clip, pasted) = clip_window("copied", None);
    assert_eq!(w.phases.take_clipboard(), None, "the control: none yet");
    assert!(w.send(&[command(Command::Copy)]).is_empty(), "none went on");
    assert_eq!(w.phases.take_clipboard(), Some((1, Arc::from("copied"))));
    assert_eq!(w.phases.take_clipboard(), None, "taken once");
    assert!(!w.phases.take_beep(), "the node handled the Copy");
    {
        let mut lease = w.phases.lease();
        lease.write_clipboard("first");
        lease.write_clipboard("last");
    }
    assert_eq!(w.phases.take_clipboard(), Some((3, Arc::from("last"))));

    let empty = paste(&mut w, "");
    assert!(w.send(&[empty]).is_empty(), "none went on");
    assert!(w.phases.take_beep(), "the node asked for the beep");
    let full = paste(&mut w, "pasted");
    assert!(w.send(&[full]).is_empty());
    assert!(
        !w.phases.take_beep(),
        "the control: no beep for a paste taken"
    );
    assert_eq!(*pasted.lock().unwrap(), ["pasted"]);
    w.phases.lease().beep();
    w.phases.lease().beep();
    assert!(w.phases.take_beep(), "a lease's ask");
    assert!(!w.phases.take_beep(), "two asks, one beep");
}

/// A Copy, then a Paste whose host read the pasteboard before this Copy
/// reached it (in one dispatch, as two chords within one produce point
/// arrive), pastes the copy, not the stale read.
#[test]
fn a_paste_read_before_an_undispatched_copy_pastes_the_copy() {
    let (mut w, _clip, pasted) = clip_window("copied", None);
    let stale = paste_seen(&mut w, "stale", 0);
    w.send(&[command(Command::Copy), stale]);
    assert_eq!(pastes(&pasted), ["copied"]);
    assert_eq!(w.phases.take_clipboard(), Some((1, Arc::from("copied"))));
}

/// A Paste that carries the window's kept write in place of its read is
/// held to the host's ceiling, as the host's read of that write would be:
/// a write longer than [`kui_types::PASTE_CEILING`] reaches no handler,
/// beeps (not for a repeat) and stays kept; one of exactly the ceiling is
/// delivered whole.
#[test]
fn a_substituted_paste_past_the_ceiling_is_refused() {
    let ceiling = kui_types::PASTE_CEILING;
    let lengths = |log: &Log| pastes(log).iter().map(String::len).collect::<Vec<_>>();
    let (mut w, _clip, pasted) = clip_window("copied", None);
    w.phases.lease().write_clipboard(&"x".repeat(ceiling + 1));
    let stale = paste_seen(&mut w, "read", 0);
    assert!(w.send(&[stale]).is_empty(), "none went on");
    assert!(lengths(&pasted).is_empty(), "no handler got it");
    assert!(w.phases.take_beep(), "refused, as the host's read would be");
    let kept = w.phases.take_clipboard().map(|(n, text)| (n, text.len()));
    assert_eq!(kept, Some((1, ceiling + 1)), "still kept, for the host");
    let held = Input::Command {
        command: Command::Paste,
        text: w.pending.text("read"),
        seen: 0,
        repeat: true,
        stamp: stamp(),
    };
    w.send(&[held]);
    assert!(lengths(&pasted).is_empty());
    assert!(!w.phases.take_beep(), "a repeat's refusal is silent");
    w.phases.lease().write_clipboard(&"y".repeat(ceiling));
    let stale = paste_seen(&mut w, "read", 0);
    w.send(&[stale]);
    assert_eq!(
        lengths(&pasted),
        [ceiling],
        "the control: the ceiling's own"
    );
    assert!(!w.phases.take_beep());
}

/// A Paste whose host had taken the window's last write pastes what it
/// read: another app's copy made after it.
#[test]
fn a_paste_that_saw_the_last_write_pastes_its_read() {
    let (mut w, _clip, pasted) = clip_window("copied", None);
    w.send(&[command(Command::Copy)]);
    assert_eq!(w.phases.take_clipboard(), Some((1, Arc::from("copied"))));
    let read = paste_seen(&mut w, "other app", 1);
    w.send(&[read]);
    assert_eq!(pastes(&pasted), ["other app"]);
}

/// The number moves at the write, not at the host's take: a Copy, then a
/// Paste stamped with the count before it and no take between, pastes the
/// copy.
#[test]
fn the_number_moves_at_the_write_not_the_take() {
    let (mut w, _clip, pasted) = clip_window("copied", None);
    w.send(&[command(Command::Copy)]);
    assert!(w.phases.take_clipboard().is_some());
    let before = w.phases.clipboard_writes();
    w.send(&[command(Command::Copy)]);
    assert_eq!(w.phases.clipboard_writes(), before.wrapping_add(1));
    let read = paste_seen(&mut w, "stale", before);
    w.send(&[read]);
    assert_eq!(pastes(&pasted), ["copied"]);
}

/// A Copy that writes nothing moves no number: one no node handles, and
/// one whose node has nothing to copy and beeps. The Paste after each
/// pastes its read, and each owes the beep.
#[test]
fn a_copy_that_writes_nothing_moves_no_number() {
    let (mut w, clip, pasted) = clip_window("copied", None);
    w.send(&[command(Command::Copy)]);
    assert!(w.phases.take_clipboard().is_some());
    let count = w.phases.clipboard_writes();
    w.phases.lease().focus(None);
    w.send(&[command(Command::Copy)]);
    assert!(w.phases.take_beep(), "nothing handled it");
    w.phases.lease().focus(Some(clip));
    let read = paste_seen(&mut w, "read", count);
    w.send(&[read]);
    assert_eq!(pastes(&pasted), ["read"]);
    assert_eq!(w.phases.clipboard_writes(), count);

    let (mut w, _clip, pasted) = clip_window("", None);
    let count = w.phases.clipboard_writes();
    let read = paste_seen(&mut w, "read", count);
    w.send(&[command(Command::Copy), read]);
    assert!(w.phases.take_beep(), "nothing to copy");
    assert_eq!(pastes(&pasted), ["read"]);
    assert_eq!(w.phases.clipboard_writes(), count);
    assert_eq!(w.phases.take_clipboard(), None);
}

/// Two writes before one take go as the newest, with its number; a Paste
/// that saw only the first pastes the second, and one that saw the second
/// pastes its read.
#[test]
fn writes_in_one_dispatch_take_as_the_newest() {
    let (mut w, _clip, pasted) = clip_window("copied", None);
    {
        let mut lease = w.phases.lease();
        lease.write_clipboard("a");
        lease.write_clipboard("b");
    }
    assert_eq!(w.phases.take_clipboard(), Some((2, Arc::from("b"))));
    let behind = paste_seen(&mut w, "a", 1);
    w.send(&[behind]);
    let level = paste_seen(&mut w, "x", 2);
    w.send(&[level]);
    assert_eq!(pastes(&pasted), ["b", "x"]);
}

/// A write from any handler orders before a Paste: a press that writes,
/// then a Paste read before it, in one dispatch, pastes the press's text.
#[test]
fn a_write_from_a_click_orders_before_a_paste() {
    let (mut w, _clip, pasted) = clip_window("copied", Some("link"));
    let stale = paste_seen(&mut w, "stale", 0);
    w.send(&[down(50.0, 50.0), up(50.0, 50.0), stale]);
    assert_eq!(pastes(&pasted), ["link"]);
}

/// A Paste that saw the last write releases the window's copy once the
/// host's is gone; a stale one does not.
#[test]
fn a_matched_paste_releases_the_kept_text() {
    let (mut w, _clip, pasted) = clip_window("copied", None);
    w.send(&[command(Command::Copy)]);
    let (number, taken) = w.phases.take_clipboard().unwrap();
    let kept = Arc::downgrade(&taken);
    drop(taken);
    let stale = paste_seen(&mut w, "stale", number.wrapping_sub(1));
    w.send(&[stale]);
    assert!(kept.upgrade().is_some(), "a stale Paste keeps it");
    let matched = paste_seen(&mut w, "read", number);
    w.send(&[matched]);
    assert!(kept.upgrade().is_none(), "a matched Paste releases it");
    assert_eq!(pastes(&pasted), ["copied", "read"]);
}

/// A held chord's repeat that nothing handles owes no beep; its press
/// does.
#[test]
fn an_unhandled_repeat_does_not_beep() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    w.frame();
    let app = Command::App(CommandId(3));
    w.send(&[repeated(app)]);
    assert!(!w.phases.take_beep(), "a repeat");
    w.send(&[command(app)]);
    assert!(w.phases.take_beep(), "the control: its press");
}
