//! A menu's commands ([`Input::Command`]): the key route, a `KEYS`
//! captor first, Select All as the text command at a focus that takes
//! text, and the beep a command nothing handles owes.

use super::dispatch_tests::{As, PLAIN, Pad, Win, down, mv, stamp, up};
use super::*;
use crate::input::{Command, CommandId, Input};

const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const KEYS: NodeFlags = NodeFlags::KEYS;
const POINTER: NodeFlags = NodeFlags::POINTER;

fn how(flags: NodeFlags, handles: bool) -> As {
    As {
        flags,
        handles,
        ..PLAIN
    }
}

/// A field: it takes the focus and pointer input, and handles nothing.
fn field() -> As {
    how(FOCUSABLE | POINTER, false)
}

fn click(w: &mut Win, x: f32, y: f32) -> Vec<String> {
    w.send(&[down(x, y), up(x, y)])
}

/// `command`, as the host sends it.
fn command(command: Command) -> Input {
    Input::Command {
        command,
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

/// Select All reaches a focus that takes text as the text command its
/// Command-A key brings, and goes no further: the panel around it, which
/// handles everything, hears nothing, and a field that does not handle it
/// owes a beep. Any other command reaches the field as the command and
/// goes on up. A focus that takes no text gets Select All as the command.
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
        let all = w.send(&[command(Command::SelectAll)]);
        if text {
            assert_eq!(all, ["field text Command(SelectAll) @110 120"]);
            assert!(w.phases.take_beep(), "the field did not handle it");
        } else {
            assert_eq!(
                all,
                [
                    "field command SelectAll @110 120",
                    "panel command SelectAll @100 100"
                ]
            );
            assert!(!w.phases.take_beep());
        }
        assert_eq!(
            w.send(&[command(Command::Undo)]),
            ["field command Undo @110 120", "panel command Undo @100 100"],
            "text: {text}"
        );
        assert_eq!(w.phases.text_dropped(), 0);
    }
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
/// field handles it, and nothing beeps.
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
        let log = w.send(&[command(Command::SelectAll)]);
        if keys {
            assert_eq!(
                log,
                [
                    "grip command SelectAll @200 200",
                    "panel command SelectAll @0 0"
                ]
            );
        } else {
            assert_eq!(log, ["field text Command(SelectAll) @10 10"]);
        }
        assert!(!w.phases.take_beep(), "keys: {keys}");
    }
}

/// A command is the user's activity, and carries its stamps.
#[test]
fn a_command_is_user_activity_with_its_stamps() {
    let input = command(Command::Paste);
    assert!(input.is_user_activity());
    let Input::Command { stamp, .. } = input else {
        unreachable!()
    };
    assert_eq!(input.stamp(), stamp);
}
