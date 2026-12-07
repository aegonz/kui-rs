//! Focus and keys: a down's focus, the focus events' order, keys up the
//! focus path and past a tooltip root, a `KEYS` captor's keys first, Tab's
//! one lap within a root, the fallback when the focused node unmounts, a
//! handler's [`EventCx::focus`], and the cause each `FocusGained` names.

use std::sync::atomic::{AtomicU64, Ordering};

use kui_types::ImeMode;

use super::dispatch_tests::{As, HANDLES, PLAIN, Pad, TAKES, Win, down, mv, stamp, up};
use super::*;
use crate::input::{
    EditDirection, EditUnit, Input, Key, Modifiers, NamedKey, Point, ScanCode, Text, TextCommand,
    TextEntry, TextInput, Utf16Range, WheelPhase,
};

const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const KEYS: NodeFlags = NodeFlags::KEYS;
const POINTER: NodeFlags = NodeFlags::POINTER;
const TAB: Key = Key::Named(NamedKey::Tab);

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

/// `key` pressed with `modifiers`; returns the log.
fn press(w: &mut Win, key: Key, modifiers: Modifiers) -> Vec<String> {
    let text = match key {
        Key::Character(c) => w.pending.text(c.encode_utf8(&mut [0; 4])),
        _ => Text::EMPTY,
    };
    w.send(&[Input::Key {
        key,
        scancode: None,
        pressed: true,
        repeat: false,
        modifiers,
        text,
        command: None,
        stamp: stamp(),
    }])
}

fn click(w: &mut Win, x: f32, y: f32) -> Vec<String> {
    w.send(&[down(x, y), up(x, y)])
}

/// A down focuses the deepest `FOCUSABLE` node among its target's
/// ancestors, `POINTER` or not, before the down is delivered; `FocusLost`
/// goes out before `FocusGained`; a down with no `FOCUSABLE` ancestor, or
/// on nothing, keeps the focus.
#[test]
fn a_down_focuses_the_deepest_focusable_ancestor_first() {
    let mut w = Win::new();
    let root = w.root();
    // A card that takes the focus but no pointer input; in it a button
    // that takes pointer input but not the focus, and a field.
    let card = w.add(
        root,
        "card",
        [100.0, 100.0, 300.0, 300.0],
        how(FOCUSABLE, false),
    );
    w.add(card, "button", [10.0, 10.0, 50.0, 50.0], HANDLES);
    let field = w.add(
        card,
        "field",
        [100.0, 10.0, 100.0, 30.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.add(field, "label", [5.0, 5.0, 20.0, 20.0], TAKES);
    w.add(root, "other", [600.0, 600.0, 50.0, 50.0], HANDLES);
    w.frame();
    assert_eq!(
        w.send(&[down(210.0, 120.0)]),
        [
            "field enter",
            "label enter",
            "field gained Pointer hidden @200 110",
            "label down 5 5",
            "field down 10 10"
        ]
    );
    assert_eq!(w.phases.focused(), Some(field));
    w.send(&[up(210.0, 120.0)]);
    assert_eq!(
        w.send(&[down(120.0, 120.0)]),
        [
            "label leave",
            "field leave",
            "button enter",
            "field lost @200 110",
            "card gained Pointer hidden @100 100",
            "button down 10 10"
        ]
    );
    assert_eq!(w.phases.focused(), Some(card));
    w.send(&[up(120.0, 120.0)]);
    let log = click(&mut w, 610.0, 610.0);
    let log = [log, click(&mut w, 900.0, 100.0)].concat();
    assert!(Win::only(&log, "gained").is_empty(), "{log:?}");
    assert!(Win::only(&log, "lost").is_empty(), "{log:?}");
    assert_eq!(w.phases.focused(), Some(card));
}

/// A key goes to the focused node, then up its ancestors to each one with
/// `KEYS` (one without is passed) until one handles it, each at its
/// origin; a later root with `KEYS` (a tooltip's) hears nothing while a
/// node has the focus, and takes the key while none has.
#[test]
fn a_key_goes_to_the_focus_then_up_its_keys_ancestors() {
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
    w.add_root("tip", how(KEYS, false));
    w.frame();
    let a = Key::Character('a');
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [r#"tip key Character('a') "a" @0 0"#]
    );
    click(&mut w, 140.0, 140.0);
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [
            r#"field key Character('a') "a" @130 130"#,
            r#"panel key Character('a') "a" @100 100"#,
            r#"root key Character('a') "a" @0 0"#
        ]
    );
    w.phases.lease().body_mut::<Pad>(panel).unwrap().handles = true;
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [
            r#"field key Character('a') "a" @130 130"#,
            r#"panel key Character('a') "a" @100 100"#
        ]
    );
}

/// `key` going down (a repeat when `repeat`) or up, with no text.
fn key_at(key: Key, pressed: bool, repeat: bool) -> Input {
    Input::Key {
        key,
        scancode: None,
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }
}

/// The window losing key focus cancels each key whose press a node
/// handled and whose release has not come: `Cancel` to that node, once for
/// all its keys and its pointer press, and each key's repeats and release
/// are swallowed until it is pressed afresh. A key released before the
/// blur, or whose press no node handled, holds nothing.
#[test]
fn the_window_losing_key_focus_cancels_the_keys_held() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let (space, enter) = (Key::Named(NamedKey::Space), Key::Named(NamedKey::Enter));
    let blur = Input::Blur { stamp: stamp() };
    let line = r#"button key Named(Space) "" @0 0"#;
    w.send(&[key_at(space, true, false), key_at(space, false, false)]);
    assert!(w.send(&[blur]).is_empty(), "released before the blur");
    w.send(&[key_at(space, true, false), key_at(enter, true, false)]);
    assert_eq!(w.send(&[blur]), ["button cancel"], "once for two keys");
    let rest = [key_at(space, true, true), key_at(enter, false, false)];
    assert!(w.send(&rest).is_empty(), "a repeat and a release swallowed");
    let fresh = [key_at(space, true, false), key_at(space, false, false)];
    assert_eq!(w.send(&fresh), [line, line], "a fresh press ends it");
    w.send(&[key_at(space, true, false), down(10.0, 10.0)]);
    assert_eq!(w.send(&[blur]), ["button cancel"], "once with the pointer");
    let rest = [up(10.0, 10.0), key_at(space, false, false)];
    assert!(w.send(&rest).is_empty(), "the up and the release swallowed");
    w.phases.lease().body_mut::<Pad>(button).unwrap().handles = false;
    assert_eq!(w.send(&[key_at(space, true, false)]), [line]);
    assert!(w.send(&[blur]).is_empty(), "a press no node handled");
}

/// A key's hold stays with the node that handled its first down: a repeat
/// another node handles (the focus moved while the key was held) moves
/// nothing, so the blur cancels the first node. A fresh press no node
/// handles ends an earlier hold whose release never came.
#[test]
fn a_repeat_moves_no_hold_and_an_unhandled_press_ends_one() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    let other = w.add(
        root,
        "other",
        [200.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER | KEYS, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let space = Key::Named(NamedKey::Space);
    let blur = Input::Blur { stamp: stamp() };
    w.send(&[key_at(space, true, false)]);
    click(&mut w, 210.0, 10.0);
    assert_eq!(w.phases.focused(), Some(other));
    let repeat = w.send(&[key_at(space, true, true)]);
    assert_eq!(repeat, [r#"other key Named(Space) "" @200 0"#]);
    assert_eq!(w.send(&[blur]), ["button cancel"], "the first down's node");
    w.send(&[key_at(space, false, false)]);
    w.send(&[key_at(space, true, false)]);
    assert_eq!(w.phases.keys_held().0, 1, "other holds it");
    w.phases.lease().body_mut::<Pad>(other).unwrap().handles = false;
    w.send(&[key_at(space, true, false)]);
    assert_eq!(w.phases.keys_held().0, 0, "a fresh press no node handled");
    assert!(w.send(&[blur]).is_empty());
}

/// A swallowed repeat is no keyboard use: after a click, a program's
/// focus move shows no ring, though a repeat of a key the blur cancelled
/// came last.
#[test]
fn a_swallowed_repeat_is_no_keyboard_use() {
    let mut w = Win::new();
    let root = w.root();
    w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    let other = w.add(
        root,
        "other",
        [200.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    let space = Key::Named(NamedKey::Space);
    w.send(&[key_at(space, true, false), Input::Blur { stamp: stamp() }]);
    click(&mut w, 10.0, 10.0);
    assert!(w.send(&[key_at(space, true, true)]).is_empty(), "swallowed");
    w.phases.lease().focus(Some(other));
    assert_eq!(
        Win::only(&w.send(&[]), "gained"),
        ["other gained Program hidden @200 0"]
    );
}

/// The keys held never outgrow their list: past eight, the oldest goes,
/// so its release after the blur is not swallowed while the others' are.
/// A fresh press of a key still held (its release was lost) makes it the
/// newest, and the blurred go first.
#[test]
fn the_keys_held_keep_to_their_list() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let keys = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'].map(Key::Character);
    let capacity = w.phases.keys_held().1;
    for key in &keys[..8] {
        w.send(&[key_at(*key, true, false)]);
    }
    w.send(&[key_at(keys[0], true, false), key_at(keys[8], true, false)]);
    assert_eq!(w.phases.keys_held(), (8, capacity), "no growth");
    assert_eq!(w.send(&[Input::Blur { stamp: stamp() }]), ["button cancel"]);
    let b = w.send(&[key_at(keys[1], false, false)]);
    assert_eq!(
        b,
        [r#"button key Character('b') "" @0 0"#],
        "the oldest went"
    );
    let a = w.send(&[key_at(keys[0], false, false)]);
    assert!(a.is_empty(), "the one pressed again stayed: {a:?}");
    for key in ['j', 'k', 'l'].map(Key::Character) {
        w.send(&[key_at(key, true, false)]);
    }
    assert_eq!(w.phases.keys_held(), (8, capacity), "no growth");
    let c = w.send(&[key_at(keys[2], false, false)]);
    assert_eq!(
        c,
        [r#"button key Character('c') "" @0 0"#],
        "blurred go first"
    );
    assert!(w.send(&[key_at(keys[4], false, false)]).is_empty());
}

/// `key` at the keyboard's `scan` going down or up, with no text.
fn key_on(key: Key, scan: u32, pressed: bool) -> Input {
    Input::Key {
        key,
        scancode: Some(ScanCode(scan)),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }
}

/// A key's press and release pair by its place on the keyboard: Shift+A
/// goes down as 'A' and, with Shift let go first, comes up as 'a', which
/// ends the hold, and after a blur that release is the one swallowed.
/// Without a scancode they pair by the logical key, so they do not.
#[test]
fn a_key_let_go_under_another_name_ends_its_hold() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let (upper, lower) = (Key::Character('A'), Key::Character('a'));
    let blur = Input::Blur { stamp: stamp() };
    let lower_line = r#"button key Character('a') "" @0 0"#;
    w.send(&[key_on(upper, 0, true), key_on(lower, 0, false)]);
    assert_eq!(w.phases.keys_held().0, 0, "the release ended the hold");
    assert!(w.send(&[blur]).is_empty(), "nothing held at the blur");
    w.send(&[key_on(upper, 0, true)]);
    assert_eq!(w.send(&[blur]), ["button cancel"]);
    assert!(
        w.send(&[key_on(lower, 0, false)]).is_empty(),
        "its release swallowed"
    );
    assert_eq!(
        w.send(&[key_on(lower, 0, true)]),
        [lower_line],
        "a fresh press"
    );
    w.send(&[key_on(lower, 0, false)]);
    w.send(&[key_at(upper, true, false), key_at(lower, false, false)]);
    assert_eq!(w.phases.keys_held().0, 1, "no scancode: 'a' is not 'A'");
    assert_eq!(w.send(&[blur]), ["button cancel"]);
}

/// Two keys that type the same character are held apart: the digit row's
/// 1 and the keypad's 1 each hold, and letting go of one leaves the other
/// held, so the blur cancels it.
#[test]
fn two_keys_that_type_one_character_hold_apart() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let one = Key::Character('1');
    w.send(&[key_on(one, 18, true), key_on(one, 83, true)]);
    assert_eq!(w.phases.keys_held().0, 2, "both held");
    w.send(&[key_on(one, 83, false)]);
    assert_eq!(w.phases.keys_held().0, 1, "the keypad's let go");
    assert_eq!(
        w.send(&[Input::Blur { stamp: stamp() }]),
        ["button cancel"],
        "the digit row's 1 still held"
    );
}

/// The blur cancels each node holding a key, once: two nodes holding a key
/// each both hear it, and so does the second while the pointer's cancel
/// reached the first. The rest of each press is swallowed.
#[test]
fn the_blur_cancels_each_node_holding_a_key() {
    let mut w = Win::new();
    let root = w.root();
    w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER, true),
    );
    let other = w.add(
        root,
        "other",
        [200.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | POINTER | KEYS, true),
    );
    w.frame();
    let (space, enter) = (Key::Named(NamedKey::Space), Key::Named(NamedKey::Enter));
    for pointer in [false, true] {
        click(&mut w, 10.0, 10.0);
        w.send(&[key_at(space, true, false)]);
        click(&mut w, 210.0, 10.0);
        assert_eq!(w.phases.focused(), Some(other));
        w.send(&[key_at(enter, true, false)]);
        if pointer {
            w.send(&[down(10.0, 10.0)]);
        }
        let blur = w.send(&[Input::Blur { stamp: stamp() }]);
        assert_eq!(
            blur,
            ["button cancel", "other cancel"],
            "pointer: {pointer}"
        );
        let mut rest = vec![key_at(space, false, false), key_at(enter, false, false)];
        if pointer {
            rest.push(up(10.0, 10.0));
        }
        assert!(w.send(&rest).is_empty(), "pointer: {pointer}");
    }
}

/// A grip under the root at `[200, 200, 50, 50]` that captures the
/// pointer at a drag's start and handles only Esc, with `KEYS` when
/// `keys`, beside a field at the window's corner. Returns both.
fn grip_and_field(w: &mut Win, keys: bool) -> (NodeId, NodeId) {
    let root = w.root();
    let field = w.add(root, "field", [0.0, 0.0, 100.0, 30.0], field());
    let flags = if keys { KEYS | POINTER } else { POINTER };
    let grip = w.add(root, "grip", [200.0, 200.0, 50.0, 50.0], how(flags, false));
    let mut lease = w.phases.lease();
    let pad = lease.body_mut::<Pad>(grip).unwrap();
    pad.drags = true;
    pad.only = "key Named(Escape)";
    (grip, field)
}

/// A node with `KEYS` that holds the pointer's capture hears a key before
/// the focus, wherever the focus is: Esc mid-drag reaches the grip that
/// captured the drag, at its origin, and stops there when the grip handles
/// it, so the field that has the focus hears nothing; a key the grip
/// passes goes on to the focus. Once the capture ends, keys go to the
/// focus first again. Control: a captor without `KEYS` hears no key.
#[test]
fn a_keys_captor_hears_a_key_before_the_focus() {
    let esc = Key::Named(NamedKey::Escape);
    let a = Key::Character('a');
    for keys in [true, false] {
        let mut w = Win::new();
        let (grip, field) = grip_and_field(&mut w, keys);
        w.frame();
        click(&mut w, 10.0, 10.0);
        w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
        assert_eq!(
            (w.phases.focused(), w.phases.captor()),
            (Some(field), Some(grip)),
            "keys: {keys}"
        );
        let (esc_log, a_log) = (
            press(&mut w, esc, Modifiers::NONE),
            press(&mut w, a, Modifiers::NONE),
        );
        if keys {
            assert_eq!(esc_log, [r#"grip key Named(Escape) "" @200 200"#]);
            assert_eq!(
                a_log,
                [
                    r#"grip key Character('a') "a" @200 200"#,
                    r#"field key Character('a') "a" @0 0"#
                ]
            );
        } else {
            assert_eq!(esc_log, [r#"field key Named(Escape) "" @0 0"#]);
            assert_eq!(a_log, [r#"field key Character('a') "a" @0 0"#]);
        }
        w.send(&[up(230.0, 210.0)]);
        assert_eq!(w.phases.captor(), None, "keys: {keys}");
        assert_eq!(
            press(&mut w, esc, Modifiers::NONE),
            [r#"field key Named(Escape) "" @0 0"#],
            "keys: {keys}"
        );
    }
}

/// A `KEYS` captor on the focus path hears a key first and once: a panel
/// that captured the press on a focused field in it hears the key before
/// the field, and the key goes on up past the panel to the root; after the
/// up, the field hears it first again. A captor that is the focus hears it
/// once, then its `KEYS` ancestors.
#[test]
fn a_keys_captor_on_the_focus_path_hears_a_key_once() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let panel = w.add(
        root,
        "panel",
        [100.0, 100.0, 500.0, 500.0],
        As {
            flags: KEYS | POINTER,
            captures: true,
            ..PLAIN
        },
    );
    let field = w.add(panel, "field", [20.0, 20.0, 100.0, 30.0], field());
    let knob = w.add(
        panel,
        "knob",
        [200.0, 20.0, 50.0, 50.0],
        how(FOCUSABLE | KEYS | POINTER, false),
    );
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(knob).unwrap();
        pad.captures_on = "down";
        pad.only = "down";
    }
    w.frame();
    let a = Key::Character('a');
    let line = |name: &str, at: &str| format!(r#"{name} key Character('a') "a" @{at}"#);
    w.send(&[down(130.0, 130.0)]);
    assert_eq!(
        (w.phases.focused(), w.phases.captor()),
        (Some(field), Some(panel))
    );
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [
            line("panel", "100 100"),
            line("field", "120 120"),
            line("root", "0 0")
        ]
    );
    w.send(&[up(130.0, 130.0)]);
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [
            line("field", "120 120"),
            line("panel", "100 100"),
            line("root", "0 0")
        ]
    );
    w.send(&[down(310.0, 130.0)]);
    assert_eq!(
        (w.phases.focused(), w.phases.captor()),
        (Some(knob), Some(knob))
    );
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [
            line("knob", "300 120"),
            line("panel", "100 100"),
            line("root", "0 0")
        ]
    );
}

/// With no focus, a `KEYS` captor hears a key before the last root with
/// `KEYS`, and once when it is that root; with no captor, the root hears
/// it as before.
#[test]
fn with_no_focus_a_keys_captor_hears_a_key_before_the_key_root() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS | POINTER).unwrap();
    w.phases.lease().body_mut::<Pad>(root).unwrap().captures_on = "down";
    let grip = w.add(
        root,
        "grip",
        [50.0, 50.0, 100.0, 100.0],
        how(KEYS | POINTER, false),
    );
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(grip).unwrap();
        pad.captures_on = "down";
        pad.only = "down";
    }
    w.add(root, "plain", [500.0, 500.0, 100.0, 100.0], TAKES);
    w.frame();
    let a = Key::Character('a');
    let line = |name: &str, at: &str| format!(r#"{name} key Character('a') "a" @{at}"#);
    w.send(&[down(60.0, 60.0)]);
    assert_eq!((w.phases.focused(), w.phases.captor()), (None, Some(grip)));
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [line("grip", "50 50"), line("root", "0 0")]
    );
    w.send(&[up(60.0, 60.0), down(510.0, 510.0)]);
    assert_eq!(w.phases.captor(), Some(root));
    assert_eq!(press(&mut w, a, Modifiers::NONE), [line("root", "0 0")]);
    w.send(&[up(510.0, 510.0)]);
    assert_eq!(w.phases.captor(), None);
    assert_eq!(press(&mut w, a, Modifiers::NONE), [line("root", "0 0")]);
}

/// A captor's key handler does not give the pointer back: a grip that
/// asks to on Esc still holds it after, and the next move comes to it.
#[test]
fn a_keys_captors_key_handler_keeps_the_capture() {
    let esc = Key::Named(NamedKey::Escape);
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "field", [0.0, 0.0, 100.0, 30.0], field());
    let grip = w.add(
        root,
        "grip",
        [200.0, 200.0, 50.0, 50.0],
        how(KEYS | POINTER, true),
    );
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(grip).unwrap();
        pad.drags = true;
        pad.releases_on = "key";
    }
    w.frame();
    click(&mut w, 10.0, 10.0);
    w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
    assert_eq!(w.phases.captor(), Some(grip));
    assert_eq!(
        press(&mut w, esc, Modifiers::NONE),
        [r#"grip key Named(Escape) "" @200 200"#]
    );
    assert_eq!(w.phases.captor(), Some(grip));
    assert_eq!(w.send(&[mv(240.0, 210.0)]), ["grip move 40 10"]);
}

/// A `KEYS` captor whose handler unmounts the focus's popup and passes the
/// key: the key goes on up the path the focus had, to its live `KEYS`
/// ancestors, and the focus falls to the deepest live `FOCUSABLE` node on
/// that path.
#[test]
fn a_keys_captor_that_unmounts_the_focus_keeps_its_path() {
    let esc = Key::Named(NamedKey::Escape);
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(
        root,
        "card",
        [100.0, 100.0, 500.0, 500.0],
        how(FOCUSABLE | KEYS, false),
    );
    let popup = w.add(card, "popup", [10.0, 10.0, 300.0, 300.0], PLAIN);
    let fd = w.add(popup, "field", [10.0, 10.0, 100.0, 30.0], field());
    let grip = w.add(
        root,
        "grip",
        [700.0, 100.0, 50.0, 50.0],
        how(KEYS | POINTER, false),
    );
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(grip).unwrap();
        pad.drags = true;
        pad.unmounts_on = ("key Named(Escape)", Some(popup));
    }
    w.frame();
    click(&mut w, 125.0, 125.0);
    w.send(&[down(710.0, 110.0), mv(730.0, 110.0)]);
    assert_eq!(
        (w.phases.focused(), w.phases.captor()),
        (Some(fd), Some(grip))
    );
    assert_eq!(
        press(&mut w, esc, Modifiers::NONE),
        [
            r#"grip key Named(Escape) "" @700 100"#,
            r#"card key Named(Escape) "" @100 100"#
        ]
    );
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(card));
}

/// A `KEYS` captor that unmounts itself on the key it handles holds the
/// pointer no longer: the next key goes to the focus.
#[test]
fn a_keys_captor_that_unmounts_itself_lets_the_focus_hear_keys() {
    let esc = Key::Named(NamedKey::Escape);
    let mut w = Win::new();
    let (grip, field) = grip_and_field(&mut w, true);
    w.phases.lease().body_mut::<Pad>(grip).unwrap().unmounts_on = ("key Named(Escape)", Some(grip));
    w.frame();
    click(&mut w, 10.0, 10.0);
    w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
    assert_eq!(
        press(&mut w, esc, Modifiers::NONE),
        [r#"grip key Named(Escape) "" @200 200"#]
    );
    w.send(&[mv(240.0, 210.0)]);
    assert_eq!(w.phases.captor(), None);
    assert_eq!(w.phases.focused(), Some(field));
    assert_eq!(
        press(&mut w, esc, Modifiers::NONE),
        [r#"field key Named(Escape) "" @0 0"#]
    );
}

/// A `KEYS` captor that handled a key's press holds the key: its release
/// comes to the captor first while it captures, and a blur cancels the
/// captor once, for the pointer's capture and the key both, and swallows
/// the key's release.
#[test]
fn a_keys_captor_holds_the_key_it_handled() {
    let esc = Key::Named(NamedKey::Escape);
    let line = r#"grip key Named(Escape) "" @200 200"#;
    let mut w = Win::new();
    grip_and_field(&mut w, true);
    w.frame();
    click(&mut w, 10.0, 10.0);
    w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
    let press_and_release = [key_at(esc, true, false), key_at(esc, false, false)];
    assert_eq!(w.send(&press_and_release), [line, line]);
    assert_eq!(w.send(&[key_at(esc, true, false)]), [line]);
    assert_eq!(w.send(&[Input::Blur { stamp: stamp() }]), ["grip cancel"]);
    assert!(w.send(&[key_at(esc, false, false)]).is_empty());
}

/// An unhandled Tab moves the focus to the next `FOCUSABLE` node in tree
/// order within the focused node's root, wrapping once; Shift-Tab to the
/// previous one. Another modifier, a handled Tab, or a lone focusable node
/// moves nothing, and a second root keeps its focus in it.
#[test]
fn tab_makes_one_lap_in_tree_order_within_the_focus_root() {
    let mut w = Win::new();
    let root = w.root();
    let fa = w.add(root, "a", [0.0, 0.0, 50.0, 50.0], field());
    let fb = w.add(root, "b", [100.0, 0.0, 200.0, 200.0], field());
    let fc = w.add(fb, "c", [10.0, 10.0, 50.0, 50.0], field());
    w.add(root, "plain", [400.0, 0.0, 50.0, 50.0], TAKES);
    let fd = w.add(root, "d", [500.0, 0.0, 50.0, 50.0], field());
    let modal = w.add_root("modal", PLAIN);
    let m1 = w.add(modal, "m1", [0.0, 600.0, 50.0, 50.0], field());
    let m2 = w.add(modal, "m2", [100.0, 600.0, 50.0, 50.0], field());
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(fa));
    let mut seen = Vec::new();
    for _ in 0..3 {
        press(&mut w, TAB, Modifiers::NONE);
        seen.push(w.phases.focused());
    }
    assert_eq!(seen, [Some(fb), Some(fc), Some(fd)]);
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [
            r#"d key Named(Tab) "" @500 0"#,
            "d lost @500 0",
            "a gained Keyboard visible @0 0"
        ],
        "it wraps"
    );
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fd), "Shift-Tab wraps back");
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fc));
    for modifiers in [Modifiers::CONTROL, Modifiers::SHIFT | Modifiers::ALT] {
        press(&mut w, TAB, modifiers);
        assert_eq!(w.phases.focused(), Some(fc), "{modifiers:?}");
    }
    w.phases.lease().body_mut::<Pad>(fc).unwrap().handles = true;
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [r#"c key Named(Tab) "" @110 10"#]
    );
    click(&mut w, 10.0, 610.0);
    assert_eq!(w.phases.focused(), Some(m1));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(m2));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(m1), "it stays in its root");
    w.phases.lease().unmount(m2).unwrap();
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [r#"m1 key Named(Tab) "" @0 600"#],
        "a lone focusable node"
    );
}

/// With no focus, Tab focuses the first `FOCUSABLE` node (Shift-Tab the
/// last) in the last root with `KEYS`, or else in the window's first
/// root: later roots without `KEYS` (a modal's, a tooltip's) are passed.
#[test]
fn with_no_focus_tab_starts_in_the_last_root_with_keys() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [0.0, 0.0, 50.0, 50.0], field());
    let b = w.add(root, "b", [100.0, 0.0, 50.0, 50.0], field());
    let modal = w.add_root("modal", PLAIN);
    w.add(modal, "m1", [0.0, 600.0, 50.0, 50.0], field());
    w.add_root("tip", PLAIN);
    w.frame();
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        ["a gained Keyboard visible @0 0"]
    );
    w.phases.lease().unmount(a).unwrap();
    assert_eq!(
        press(&mut w, TAB, Modifiers::SHIFT),
        ["b gained Keyboard visible @100 0"]
    );
    w.phases.lease().set_flags(modal, KEYS).unwrap();
    w.phases.lease().unmount(b).unwrap();
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [
            r#"modal key Named(Tab) "" @0 0"#,
            "m1 gained Keyboard visible @0 600"
        ]
    );
}

/// When the focused node unmounts, the focus falls to the deepest live
/// `FOCUSABLE` node on its last path (a node without the flag is passed,
/// and so is a shallower focusable one), at the re-test after the frame;
/// with none left, at the next input, to none.
#[test]
fn an_unmounted_focus_falls_to_the_deepest_live_focusable_on_its_path() {
    let mut w = Win::new();
    let root = w.root();
    let outer = w.add(
        root,
        "outer",
        [0.0, 0.0, 1000.0, 1000.0],
        how(FOCUSABLE, false),
    );
    let card = w.add(
        outer,
        "card",
        [100.0, 100.0, 500.0, 500.0],
        how(FOCUSABLE, false),
    );
    let group = w.add(card, "group", [10.0, 10.0, 300.0, 300.0], PLAIN);
    let field = w.add(group, "field", [10.0, 10.0, 100.0, 30.0], field());
    w.frame();
    click(&mut w, 125.0, 125.0);
    assert_eq!(w.phases.focused(), Some(field));
    w.phases.rehover(w.now);
    w.take();
    w.phases.lease().unmount(group).unwrap();
    w.phases.rehover(w.now);
    assert!(w.take().is_empty(), "it waits for the frame");
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["card gained Program hidden @100 100"]);
    assert_eq!(w.phases.focused(), Some(card));
    w.phases.lease().unmount(outer).unwrap();
    assert!(press(&mut w, Key::Character('x'), Modifiers::NONE).is_empty());
    assert_eq!(w.phases.focused(), None);
}

/// A handler takes the focus for its node once the input is delivered: a
/// list that hears its item's unhandled key takes it. A node without
/// `FOCUSABLE` cannot take it, and a focus event's handler cannot either
/// (the list's `FocusLost` does not take it back).
#[test]
fn a_handler_takes_the_focus_for_its_focusable_node() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let list = w.add(
        root,
        "list",
        [0.0, 0.0, 500.0, 500.0],
        how(FOCUSABLE | KEYS, false),
    );
    let item = w.add(list, "item", [0.0, 0.0, 100.0, 20.0], field());
    w.frame();
    w.phases.lease().body_mut::<Pad>(root).unwrap().focuses = true;
    w.phases.lease().body_mut::<Pad>(list).unwrap().focuses = true;
    let x = Key::Character('x');
    assert_eq!(
        press(&mut w, x, Modifiers::NONE),
        [r#"root key Character('x') "x" @0 0"#]
    );
    assert_eq!(w.phases.focused(), None, "the root is not FOCUSABLE");
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(item));
    assert_eq!(
        press(&mut w, x, Modifiers::NONE),
        [
            r#"item key Character('x') "x" @0 0"#,
            r#"list key Character('x') "x" @0 0"#,
            r#"root key Character('x') "x" @0 0"#,
            "item lost @0 0",
            "list gained Keyboard visible @0 0"
        ]
    );
    assert_eq!(w.phases.focused(), Some(list));
    let log = w.send(&[down(10.0, 10.0)]);
    assert_eq!(
        [Win::only(&log, "lost"), Win::only(&log, "gained")].concat(),
        ["list lost @0 0", "item gained Pointer hidden @0 0"]
    );
    assert_eq!(w.phases.focused(), Some(item));
}

/// A focus asked in an `Enter` handler, on a move with no press, is taken
/// at that input's end, by the pointer; so is one asked in a `Cancel`
/// handler when the next input finds the press's target gone, by the
/// program.
#[test]
fn a_focus_asked_on_enter_or_on_cancel_is_taken() {
    let mut w = Win::new();
    let root = w.root();
    let entry = w.add(root, "entry", [0.0, 0.0, 100.0, 100.0], field());
    let list = w.add(root, "list", [200.0, 0.0, 300.0, 300.0], how(POINTER, true));
    let row = w.add(list, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    w.frame();
    w.phases.lease().body_mut::<Pad>(entry).unwrap().asks_on = "enter";
    let log = w.send(&[mv(10.0, 10.0)]);
    assert_eq!(w.phases.focused(), Some(entry), "asked on its enter");
    assert_eq!(
        Win::only(&log, "gained"),
        ["entry gained Pointer hidden @0 0"]
    );
    // The list handles the press on its row, nothing focusable under it.
    w.send(&[down(210.0, 10.0)]);
    assert_eq!(w.phases.focused(), Some(entry));
    {
        let mut lease = w.phases.lease();
        lease.set_flags(list, POINTER | FOCUSABLE).unwrap();
        lease.body_mut::<Pad>(list).unwrap().asks_on = "cancel";
        lease.unmount(row).unwrap();
    }
    let log = w.send(&[mv(220.0, 20.0)]);
    assert!(log.contains(&"list cancel".to_owned()), "{log:?}");
    assert_eq!(w.phases.focused(), Some(list), "asked on its cancel");
    assert_eq!(
        Win::only(&log, "gained"),
        ["list gained Program hidden @200 0"]
    );
}

/// A lease moves the focus outside any handler: at the next hover re-test,
/// or at the next dispatch with no input waiting. `None` clears it, and a
/// node without `FOCUSABLE` changes nothing.
#[test]
fn a_lease_moves_the_focus_and_clears_it() {
    let mut w = Win::new();
    let root = w.root();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 40.0, 100.0, 20.0], field());
    let plain = w.add(root, "plain", [0.0, 80.0, 100.0, 20.0], TAKES);
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(fa));
    // The re-test of the first frame, so the next one has nothing new.
    w.phases.rehover(w.now);
    w.take();
    w.phases.lease().focus(Some(fb));
    w.phases.rehover(w.now);
    assert_eq!(
        w.phases.focused(),
        Some(fb),
        "at a re-test with nothing new"
    );
    assert_eq!(w.take(), ["fa lost @0 0", "fb gained Program hidden @0 40"]);
    w.phases.lease().focus(None);
    assert_eq!(
        w.send(&[]),
        ["fb lost @0 40"],
        "at a dispatch with no input"
    );
    assert_eq!(w.phases.focused(), None);
    w.phases.lease().focus(Some(fa));
    w.phases.lease().focus(Some(plain));
    assert!(
        w.send(&[]).is_empty(),
        "the last ask wins, and plain cannot"
    );
    assert_eq!(w.phases.focused(), None);
}

/// A modal root mounted over a focused field takes the keys and Tab once
/// its opener clears the focus through the lease; a root's key handler can
/// focus a field through its lease (a hotkey to a search field).
#[test]
fn a_lease_focus_gives_a_modal_root_the_keys() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let search = w.add(root, "search", [0.0, 0.0, 100.0, 20.0], field());
    let other = w.add(root, "other", [0.0, 40.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 10.0, 50.0);
    assert_eq!(w.phases.focused(), Some(other));
    let modal = w.add_root("modal", how(KEYS | POINTER, false));
    let ok = w.add(modal, "ok", [0.0, 0.0, 100.0, 20.0], field());
    w.phases.lease().focus(None);
    w.frame();
    w.take();
    let x = Key::Character('x');
    assert_eq!(
        press(&mut w, x, Modifiers::NONE),
        ["other lost @0 40", r#"modal key Character('x') "x" @0 0"#],
        "the ask lands before the key"
    );
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(ok), "Tab starts in the modal");
    w.phases.lease().unmount(modal).unwrap();
    w.frame();
    w.phases.rehover(w.now);
    w.phases.lease().body_mut::<Pad>(root).unwrap().leases_focus = ("key", Some(search));
    w.take();
    let log = press(&mut w, x, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(search), "the root's hotkey");
    assert_eq!(
        Win::only(&log, "gained"),
        ["search gained Program visible @0 0"],
        "a lease's ask is the program's, in a key's handler too"
    );
}

/// A wheel's handler takes the focus by the pointer, as an `Enter`'s does
/// (a key's handler takes it by the keyboard: see
/// `a_handler_takes_the_focus_for_its_focusable_node`).
#[test]
fn a_wheels_handler_takes_the_focus_by_the_pointer() {
    let mut w = Win::new();
    let root = w.root();
    let pane = w.add(root, "pane", [0.0, 0.0, 100.0, 100.0], field());
    w.frame();
    w.phases.lease().body_mut::<Pad>(pane).unwrap().asks_on = "wheel";
    w.send(&[mv(10.0, 10.0)]);
    let wheel = Input::Wheel {
        delta: Point::new(0.0, 40.0),
        phase: WheelPhase::None,
        stamp: stamp(),
    };
    assert_eq!(
        Win::only(&w.send(&[wheel]), "gained"),
        ["pane gained Pointer hidden @0 0"]
    );
    assert_eq!(w.phases.focused(), Some(pane));
}

/// A focus event's handler cannot move the focus through its lease either,
/// so two nodes cannot pass it back and forth.
#[test]
fn a_focus_events_handler_cannot_lease_the_focus() {
    let mut w = Win::new();
    let root = w.root();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 40.0, 100.0, 20.0], field());
    w.frame();
    w.phases.lease().body_mut::<Pad>(fa).unwrap().leases_focus = ("gained", Some(fb));
    w.phases.lease().body_mut::<Pad>(fb).unwrap().leases_focus = ("gained", Some(fa));
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(fa));
    assert!(w.send(&[]).is_empty(), "no ask left over");
    assert_eq!(w.phases.focused(), Some(fa));
    w.phases.lease().body_mut::<Pad>(fa).unwrap().leases_focus = ("lost", Some(fa));
    w.phases.lease().body_mut::<Pad>(fb).unwrap().leases_focus = ("", None);
    click(&mut w, 10.0, 50.0);
    assert!(w.send(&[]).is_empty(), "nor in its lost handler");
    assert_eq!(w.phases.focused(), Some(fb));
}

/// In one handler `EventCx::focus` wins over its lease's ask; an ask made
/// earlier in an input outlives the focus a down moves in that input, and
/// lands at its end.
#[test]
fn a_handlers_own_focus_wins_and_an_earlier_ask_outlives_a_down() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 40.0, 100.0, 20.0], field());
    let card = w.add(root, "card", [0.0, 100.0, 300.0, 300.0], TAKES);
    let fc = w.add(card, "fc", [0.0, 0.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 10.0, 10.0);
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(fa).unwrap();
        pad.asks_on = "key";
        pad.leases_focus = ("key", Some(fb));
    }
    press(&mut w, Key::Character('x'), Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fa), "its own ask wins");
    w.phases.lease().body_mut::<Pad>(card).unwrap().leases_focus = ("enter", Some(fb));
    // Straight onto the card's field: the card's Enter asks first, then
    // the down focuses fc, then the ask lands.
    w.send(&[down(10.0, 110.0)]);
    assert_eq!(w.phases.focused(), Some(fb));
    assert!(w.phases.hovered().any(|node| node == fc));
}

/// An ask for a node that unmounts before it lands changes nothing; an
/// ask made while the focus is stale (its node unmounted) moves it with no
/// `FocusLost` and no fallback.
#[test]
fn a_lease_ask_for_a_gone_node_and_one_from_a_stale_focus() {
    let mut w = Win::new();
    let root = w.root();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 40.0, 100.0, 20.0], field());
    let fc = w.add(root, "fc", [0.0, 80.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 10.0, 10.0);
    w.take();
    w.phases.lease().focus(Some(fb));
    w.phases.lease().unmount(fb).unwrap();
    assert!(w.send(&[]).is_empty());
    assert_eq!(w.phases.focused(), Some(fa));
    w.phases.lease().unmount(fa).unwrap();
    w.phases.lease().focus(Some(fc));
    assert_eq!(w.send(&[]), ["fc gained Program hidden @0 80"]);
    assert_eq!(w.phases.focused(), Some(fc));
}

/// Tab passes a `FOCUSABLE` node laid out at zero size (it cannot be
/// seen), both ways.
#[test]
fn tab_passes_a_zero_size_node() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    w.add(root, "hidden", [0.0, 30.0, 0.0, 0.0], field());
    w.add(root, "flat", [0.0, 30.0, 100.0, 0.0], field());
    let fb = w.add(root, "fb", [0.0, 40.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 10.0, 10.0);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb));
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fa));
}

/// A node mounted since the last frame has no layout yet, so Tab stops at
/// it: a modal opened in the same batch as the Tab takes the focus.
#[test]
fn tab_stops_at_a_node_not_laid_out_yet() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 10.0, 10.0);
    let modal = w.add_root("modal", how(KEYS | POINTER, false));
    let ok = w.add(modal, "ok", [0.0, 0.0, 100.0, 20.0], field());
    w.phases.lease().focus(None);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(ok));
}

/// A node its parent hides (the parent's run does not measure it, as a
/// tab pane does) is no Tab stop, both ways, and neither is a node mounted
/// under it since the last frame, though that one awaits its first layout;
/// shown again, both are stops. Focused when hidden, with no ancestor that
/// takes the focus, it falls to none (F-619).
#[test]
fn tab_passes_a_hidden_node() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let pane = w.add(root, "pane", [0.0, 30.0, 200.0, 100.0], PLAIN);
    let inner = w.add(pane, "inner", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 140.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 10.0, 10.0);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(inner), "shown, it is a stop");
    w.hide(pane, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), None, "no ancestor takes it");
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fa));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb), "hidden, Tab passes it");
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fa), "and Shift-Tab does");
    let late = w.add(inner, "late", [0.0, 0.0, 50.0, 20.0], field());
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb), "nor a node new under it");
    w.hide(pane, 0, false);
    w.frame();
    w.phases.rehover(w.now);
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(late), "shown again");
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(inner));
}

/// Tab's first stop with no focus, and its wrap past the last stop, pass
/// hidden nodes too, both ways, and so do nodes mounted two levels under a
/// hidden one since the last frame (F-619).
#[test]
fn tab_starts_and_wraps_past_hidden_nodes() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let front = w.add(root, "front", [0.0, 0.0, 200.0, 40.0], PLAIN);
    let first = w.add(front, "first", [0.0, 0.0, 100.0, 20.0], field());
    let fa = w.add(root, "fa", [0.0, 50.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 80.0, 100.0, 20.0], field());
    let back = w.add(root, "back", [0.0, 110.0, 200.0, 40.0], PLAIN);
    w.add(back, "last", [0.0, 0.0, 100.0, 20.0], field());
    w.hide(front, 0, true);
    w.hide(back, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fa), "the first stop shown");
    w.phases.lease().focus(None);
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fb), "the last stop shown");
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fa), "Tab wraps past both");
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fb), "and Shift-Tab does");
    let group = w.add(first, "group", [0.0, 0.0, 100.0, 20.0], PLAIN);
    w.add(group, "deep", [0.0, 0.0, 50.0, 20.0], field());
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fa), "nor a node two levels new");
}

/// Tab's second scan skips hidden subtrees without losing tree order when
/// the current focus sits inside a hidden subtree (either hidden before
/// `rehover` runs, or focused on trust while a frame is wanted), skips
/// zero-area nodes alongside hidden subtrees, and visits newly mounted
/// stops under visible subtrees while skipping newly mounted nodes under
/// hidden subtrees (F-626).
#[test]
fn tab_from_focus_inside_hidden_subtree_preserves_order() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let pane = w.add(root, "pane", [0.0, 30.0, 200.0, 100.0], PLAIN);
    let inner_before = w.add(pane, "inner_before", [0.0, 0.0, 100.0, 20.0], field());
    let inner_mid = w.add(pane, "inner_mid", [0.0, 25.0, 100.0, 20.0], field());
    let _inner_after = w.add(pane, "inner_after", [0.0, 50.0, 100.0, 20.0], field());
    let _zero = w.add(root, "zero", [0.0, 130.0, 0.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 140.0, 100.0, 20.0], field());
    let fc = w.add(root, "fc", [0.0, 170.0, 100.0, 20.0], field());
    w.frame();

    // Focus `inner_mid` inside `pane`, then hide `pane` (root's child 1)
    // without calling `rehover` yet so `focus` still sits inside the hidden
    // subtree.
    click(&mut w, 10.0, 58.0);
    assert_eq!(w.phases.focused(), Some(inner_mid));
    w.hide(root, 1, true);
    w.frame();
    assert_eq!(w.phases.focused(), Some(inner_mid));

    // Forward Tab from hidden `inner_mid` must land on `fb` (skipping the
    // hidden subtree's tail AND zero-area `_zero`, not wrapping to `fa`).
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb), "forward past hidden subtree");

    // Re-focus `inner_mid` on trust while a frame is wanted (no rehover yet),
    // then Shift-Tab must land on `fa` (not wrap to `fc`).
    w.hide(root, 1, true);
    w.phases.lease().focus(Some(inner_mid));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(inner_mid), "trusted focus");
    press(&mut w, TAB, Modifiers::SHIFT);
    assert_eq!(w.phases.focused(), Some(fa), "backward past hidden subtree");

    // Same when the focused node is newly mounted inside the hidden subtree
    // (`committed == None` and `!built.since_mount()`, hidden via ancestor).
    let fresh_hidden = w.add(
        inner_before,
        "fresh_hidden",
        [0.0, 0.0, 50.0, 20.0],
        field(),
    );
    w.phases.lease().focus(Some(fresh_hidden));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(fresh_hidden));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(
        w.phases.focused(),
        Some(fb),
        "forward from newly mounted focus under hidden ancestor"
    );

    // Meanwhile a newly mounted stop under a visible node (`fb`) is still
    // reached across the hidden subtree and zero-area node, while
    // `fresh_hidden` is skipped.
    let fresh_shown = w.add(fb, "fresh_shown", [0.0, 0.0, 50.0, 20.0], field());
    w.phases.lease().focus(Some(fa));
    w.send(&[]);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(
        w.phases.focused(),
        Some(fresh_shown),
        "newly mounted stop under visible node is kept"
    );
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fc));
}

/// A hidden node stays hidden across the frame count's wrap, which forgets
/// every Build stamp: Tab still passes it, and shown again it is a stop.
#[test]
fn a_hidden_node_stays_hidden_across_the_frame_counts_wrap() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let fa = w.add(root, "fa", [0.0, 0.0, 100.0, 20.0], field());
    let pane = w.add(root, "pane", [0.0, 30.0, 200.0, 100.0], PLAIN);
    let inner = w.add(pane, "inner", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(root, "fb", [0.0, 140.0, 100.0, 20.0], field());
    w.frame();
    w.hide(pane, 0, true);
    w.frame();
    w.phases.number = u32::MAX;
    w.frame();
    assert_eq!(w.phases.number, 1, "the count wrapped");
    click(&mut w, 10.0, 10.0);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb), "still hidden");
    w.hide(pane, 0, false);
    w.frame();
    w.phases.lease().focus(Some(fa));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(inner), "shown again");
}

/// A focused node its parent hides keeps the focus no longer: at the hover
/// re-test after the frame that hid it, the focus falls to the deepest
/// `FOCUSABLE` ancestor that is not hidden (a hidden one is passed), as on
/// an unmount, and the keys go there; a re-test skipped after that frame
/// is made up at the next. A focus asked for a hidden node is refused
/// while no frame is wanted, and lands on trust while one is: kept when
/// that frame shows the node, a re-test before it included, and taken
/// back after it when it does not. A node focused while it awaits its
/// first layout, which that layout then passes over, falls back at the
/// re-test after it, a re-test before it included (F-619).
#[test]
fn a_hidden_focus_falls_to_the_deepest_shown_focusable_ancestor() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(
        root,
        "card",
        [0.0, 0.0, 500.0, 500.0],
        how(FOCUSABLE | KEYS, false),
    );
    let pane = w.add(
        card,
        "pane",
        [0.0, 0.0, 300.0, 300.0],
        how(FOCUSABLE, false),
    );
    let group = w.add(pane, "group", [10.0, 10.0, 200.0, 200.0], PLAIN);
    let inner = w.add(group, "field", [10.0, 10.0, 100.0, 30.0], field());
    w.frame();
    click(&mut w, 25.0, 25.0);
    assert_eq!(w.phases.focused(), Some(inner));
    w.phases.rehover(w.now);
    w.take();
    w.hide(card, 0, true);
    w.frame();
    assert_eq!(w.phases.focused(), Some(inner), "until the re-test");
    // No re-test after the hiding frame: the next one makes it up.
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(
        Win::only(&w.take(), "gained"),
        ["card gained Program hidden @0 0"]
    );
    assert_eq!(w.phases.focused(), Some(card));
    assert_eq!(
        press(&mut w, Key::Character('x'), Modifiers::NONE),
        [r#"card key Character('x') "x" @0 0"#]
    );
    w.phases.lease().focus(Some(inner));
    assert!(w.send(&[]).is_empty(), "no frame is wanted: no focus");
    assert_eq!(w.phases.focused(), Some(card));
    // Shown and asked for in one go, as a tab shows its page and focuses
    // its field: the focus lands on trust, and stays. A frame with no
    // re-test after it first, so the re-test before the next frame runs.
    w.hide(card, 1, true);
    w.frame();
    w.hide(card, 0, false);
    w.phases.lease().focus(Some(inner));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(inner), "on trust");
    w.phases.rehover(w.now);
    assert_eq!(
        w.phases.focused(),
        Some(inner),
        "a re-test before the frame"
    );
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(inner), "the frame showed it");
    // The trust is spent once shown: a hide in a frame whose count has the
    // grant's low byte (256 frames on) moves the focus as any other.
    w.phases.number += 254;
    // Asked for while a frame is wanted that does not show it.
    w.hide(card, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(card));
    w.hide(card, 1, true);
    w.phases.lease().focus(Some(inner));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(inner), "on trust");
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(card), "still hidden: taken back");
    w.take();
    // A node mounted where the card does not measure it, and focused at
    // once: it awaits its first layout, so the focus lands, and stays at a
    // re-test before the frame; the frame passes it over.
    w.hide(card, 1, true);
    w.frame();
    let late = w.add(card, "late", [0.0, 400.0, 100.0, 30.0], field());
    w.phases.lease().focus(Some(late));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(late));
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(late), "it awaits its first layout");
    w.frame();
    w.phases.rehover(w.now);
    // Shown with a ring: the last input that tells was a key press.
    assert_eq!(
        Win::only(&w.take(), "gained"),
        ["card gained Program visible @0 0"]
    );
    assert_eq!(w.phases.focused(), Some(card));
}

/// An ask for the node that has the focus, once a frame hid it, takes no
/// trust: the re-test owed to that frame moves the focus on (F-619).
#[test]
fn an_ask_for_the_hidden_focus_itself_takes_no_trust() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(
        root,
        "card",
        [0.0, 0.0, 500.0, 500.0],
        how(FOCUSABLE | KEYS, false),
    );
    let inner = w.add(card, "field", [10.0, 10.0, 100.0, 30.0], field());
    w.frame();
    click(&mut w, 25.0, 25.0);
    assert_eq!(w.phases.focused(), Some(inner));
    w.phases.rehover(w.now);
    w.hide(card, 0, true);
    w.frame();
    // A frame is wanted, and the ask lands before the re-test owed.
    w.hide(card, 1, true);
    w.phases.lease().focus(Some(inner));
    w.send(&[]);
    w.phases.rehover(w.now);
    assert_eq!(w.phases.focused(), Some(card));
}

/// A program's move follows the last input that tells, not the focus it
/// moves from: after Tab, a list's arrow key that moves the focus through
/// its lease shows the ring; after a click on nothing focusable, a move
/// from that visible focus shows none; after a click on a row, a key
/// press then a move shows it, and so does the list's arrow.
#[test]
fn a_programs_move_follows_the_last_key_or_click() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let list = w.add(root, "list", [0.0, 0.0, 300.0, 300.0], how(KEYS, false));
    let fa = w.add(list, "a", [0.0, 0.0, 100.0, 20.0], field());
    let fb = w.add(list, "b", [0.0, 40.0, 100.0, 20.0], field());
    w.add(root, "plain", [500.0, 500.0, 50.0, 50.0], TAKES);
    w.frame();
    w.phases.lease().body_mut::<Pad>(list).unwrap().leases_focus =
        ("key Named(ArrowDown)", Some(fb));
    let log = press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(
        Win::only(&log, "gained"),
        ["a gained Keyboard visible @0 0"]
    );
    let log = press(&mut w, Key::Named(NamedKey::ArrowDown), Modifiers::NONE);
    assert_eq!(
        Win::only(&log, "gained"),
        ["b gained Program visible @0 40"],
        "the arrow's move, after Tab"
    );
    // A click on nothing focusable keeps the focus, and is the last input.
    click(&mut w, 510.0, 510.0);
    assert_eq!(w.phases.focused(), Some(fb));
    w.phases.lease().focus(Some(fa));
    assert_eq!(
        Win::only(&w.send(&[]), "gained"),
        ["a gained Program hidden @0 0"],
        "a click came last, though b's focus was visible"
    );
    click(&mut w, 10.0, 50.0);
    press(&mut w, Key::Character('x'), Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fb));
    w.phases.lease().focus(Some(fa));
    assert_eq!(
        Win::only(&w.send(&[]), "gained"),
        ["a gained Program visible @0 0"],
        "a key came last, though b's focus was a click's"
    );
    w.phases.lease().body_mut::<Pad>(list).unwrap().leases_focus = ("key Named(ArrowUp)", Some(fa));
    let log = click(&mut w, 10.0, 50.0);
    assert_eq!(Win::only(&log, "gained"), ["b gained Pointer hidden @0 40"]);
    let log = press(&mut w, Key::Named(NamedKey::ArrowUp), Modifiers::NONE);
    assert_eq!(
        Win::only(&log, "gained"),
        ["a gained Program visible @0 0"],
        "a click on a row, then the list's arrow"
    );
}

/// The fallback after a key is visible: a field in a popup, focused by Tab,
/// whose Esc handler unmounts the popup, gives the focus to the card around
/// it with the ring.
#[test]
fn the_fallback_after_esc_keeps_a_keyboard_focus_visible() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(
        root,
        "card",
        [100.0, 100.0, 500.0, 500.0],
        how(FOCUSABLE, false),
    );
    let popup = w.add(card, "popup", [10.0, 10.0, 300.0, 300.0], PLAIN);
    let fd = w.add(popup, "field", [10.0, 10.0, 100.0, 30.0], field());
    w.frame();
    w.phases.lease().body_mut::<Pad>(fd).unwrap().unmounts_on = ("key Named(Escape)", Some(popup));
    press(&mut w, TAB, Modifiers::NONE);
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(fd));
    press(&mut w, Key::Named(NamedKey::Escape), Modifiers::NONE);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["card gained Program visible @100 100"]);
    assert_eq!(w.phases.focused(), Some(card));
}

/// With no focus to move from, a program's move shows the ring when the
/// last input that tells was a key press or typed text: none before any
/// input, one after a key, none after a click, one after a composition; a
/// key's release, a modifier pressed alone and an unmark tell nothing.
#[test]
fn with_no_focus_a_programs_move_follows_the_last_key_or_click() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let fa = w.add(root, "a", [0.0, 0.0, 100.0, 20.0], field());
    w.add(root, "plain", [500.0, 500.0, 50.0, 50.0], TAKES);
    w.frame();
    let moved = |w: &mut Win| {
        w.phases.lease().focus(Some(fa));
        let gained = Win::only(&w.send(&[]), "gained");
        w.phases.lease().focus(None);
        w.send(&[]);
        gained
    };
    assert_eq!(moved(&mut w), ["a gained Program hidden @0 0"], "no input");
    press(&mut w, Key::Character('x'), Modifiers::NONE);
    assert_eq!(moved(&mut w), ["a gained Program visible @0 0"], "a key");
    click(&mut w, 510.0, 510.0);
    assert_eq!(moved(&mut w), ["a gained Program hidden @0 0"], "a click");
    w.send(&[Input::Key {
        key: Key::Character('x'),
        scancode: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }]);
    assert_eq!(
        moved(&mut w),
        ["a gained Program hidden @0 0"],
        "a key's release"
    );
    for modifier in [NamedKey::Shift, NamedKey::Super, NamedKey::CapsLock] {
        press(&mut w, Key::Named(modifier), Modifiers::NONE);
        assert_eq!(
            moved(&mut w),
            ["a gained Program hidden @0 0"],
            "{modifier:?} alone"
        );
    }
    w.send(&[mv(20.0, 10.0)]);
    press(&mut w, Key::Named(NamedKey::ArrowDown), Modifiers::NONE);
    w.send(&[mv(30.0, 10.0)]);
    assert_eq!(
        moved(&mut w),
        ["a gained Program visible @0 0"],
        "a move tells nothing"
    );
    click(&mut w, 510.0, 510.0);
    w.send(&[text(TextInput::Unmark)]);
    assert_eq!(
        moved(&mut w),
        ["a gained Program hidden @0 0"],
        "an unmark tells nothing"
    );
    let composed = w.pending.text("k");
    w.send(&[text(TextInput::Mark {
        text: composed,
        selected: Utf16Range::new(1, 1),
        replace: None,
    })]);
    assert_eq!(
        moved(&mut w),
        ["a gained Program visible @0 0"],
        "a composition"
    );
}

/// `input` from the host's text system, numbered in the order made, as
/// part of no composition.
pub(super) fn text(input: TextInput) -> Input {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    Input::Text {
        input,
        entry: TextEntry::fresh(SEQ.fetch_add(1, Ordering::Relaxed) + 1),
        stamp: stamp(),
    }
}

/// A text field in a panel with `KEYS`, focused by a click: its text
/// events, and its keys.
fn text_field(w: &mut Win, flags: NodeFlags) -> NodeId {
    let root = w.root();
    let panel = w.add(root, "panel", [100.0, 100.0, 400.0, 200.0], how(KEYS, true));
    let field = w.add(panel, "field", [10.0, 20.0, 200.0, 30.0], how(flags, false));
    w.frame();
    click(w, 120.0, 130.0);
    assert_eq!(w.phases.focused(), Some(field));
    field
}

/// Text input goes to the focused node when it has `TEXT_INPUT`, at its
/// origin, with its text from the arena, and goes no further: the panel
/// with `KEYS` around it, which handles everything, hears none of it.
#[test]
fn text_input_goes_to_a_focused_text_node_only() {
    let mut w = Win::new();
    text_field(&mut w, field().flags | NodeFlags::TEXT_INPUT);
    let insert = w.pending.text("é");
    let marked = w.pending.text("かな");
    let selected = Utf16Range::new(2, 2);
    let log = w.send(&[
        text(TextInput::Insert {
            text: insert,
            typed: None,
            replace: None,
        }),
        text(TextInput::Mark {
            text: marked,
            selected,
            replace: None,
        }),
        text(TextInput::Unmark),
        text(TextInput::Command(TextCommand::SelectAll)),
    ]);
    assert_eq!(
        log,
        [
            "field text Insert { text: \"é\", replace: None } @110 120".to_owned(),
            format!(
                "field text Mark {{ text: \"かな\", selected: {selected:?}, replace: None }} @110 120"
            ),
            "field text Unmark @110 120".to_owned(),
            "field text Command(SelectAll) @110 120".to_owned(),
        ]
    );
    assert_eq!(w.phases.text_dropped(), 0);
}

/// A key carries the command the host's text system picked for it, and
/// still bubbles as a key does.
#[test]
fn a_key_carries_its_command() {
    let mut w = Win::new();
    text_field(&mut w, field().flags | NodeFlags::TEXT_INPUT);
    let command = TextCommand::Move {
        dir: EditDirection::Left,
        unit: EditUnit::Word,
        extend: true,
    };
    let log = w.send(&[Input::Key {
        key: Key::Named(NamedKey::ArrowLeft),
        scancode: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::ALT | Modifiers::SHIFT,
        text: Text::EMPTY,
        command: Some(command),
        stamp: stamp(),
    }]);
    assert_eq!(
        log,
        [
            format!("field key Named(ArrowLeft) \"\" {command:?} @110 120"),
            format!("panel key Named(ArrowLeft) \"\" {command:?} @100 100"),
        ]
    );
}

/// Text input at a focus without `TEXT_INPUT`, or with no focus, is
/// dropped and counted, an untyped insert too: nothing hears it.
#[test]
fn text_input_without_a_text_focus_is_dropped_and_counted() {
    let mut w = Win::new();
    text_field(&mut w, field().flags);
    assert!(w.send(&[text(TextInput::Unmark)]).is_empty());
    assert_eq!(w.phases.text_dropped(), 1);
    w.phases.lease().focus(None);
    w.send(&[]);
    assert_eq!(w.phases.focused(), None);
    let log = w.send(&[text(TextInput::Command(TextCommand::SelectAll))]);
    assert!(log.is_empty(), "{log:?}");
    assert_eq!(w.phases.text_dropped(), 2);
    let insert = w.pending.text("a");
    assert!(
        w.send(&[text(TextInput::Insert {
            text: insert,
            typed: None,
            replace: None,
        })])
        .is_empty()
    );
    assert_eq!(w.phases.text_dropped(), 3);
}

/// The host hears whether the focus takes text from the text client's
/// snapshot, whose owner the flag decides: a focus move, a flag change on
/// the focused node, and an unmount (before the fallback moves the focus)
/// each publish a snapshot with its mode once.
#[test]
fn the_text_focus_rides_in_the_snapshot() {
    let mut w = Win::new();
    let mode = |w: &mut Win| w.phases.take_ime().map(|snapshot| snapshot.mode());
    assert_eq!(mode(&mut w), None, "no focus takes no text");
    let flags = field().flags | NodeFlags::TEXT_INPUT;
    let field = text_field(&mut w, flags);
    assert_eq!(mode(&mut w), Some(ImeMode::Text));
    assert_eq!(mode(&mut w), None, "taken once");
    w.phases.lease().set_flags(field, field_flags()).unwrap();
    assert_eq!(mode(&mut w), Some(ImeMode::Disabled), "the flag cleared");
    w.phases.lease().set_flags(field, flags).unwrap();
    assert_eq!(mode(&mut w), Some(ImeMode::Text), "the flag set");
    w.phases.lease().unmount(field).unwrap();
    assert_eq!(mode(&mut w), Some(ImeMode::Disabled), "unmounted");
    w.frame();
    w.send(&[mv(5.0, 5.0)]);
    assert_eq!(w.phases.focused(), None, "the fallback found no field");
    assert_eq!(mode(&mut w), None);
}

fn field_flags() -> NodeFlags {
    field().flags
}
