//! Focus and keys: a down's focus, the focus events' order, keys up the
//! focus path and past a tooltip root, a `KEYS` captor's keys first, Tab's
//! one lap within a root, the fallback when the focused node unmounts, a
//! handler's [`EventCx::focus`], and the cause each `FocusGained` names.

use std::sync::atomic::{AtomicU64, Ordering};

use kui_types::ImeMode;

use super::dispatch_tests::{As, HANDLES, OnReveal, PLAIN, Pad, TAKES, Win, down, mv, stamp, up};
use super::*;
use crate::input::{
    BlurCause, Button, EditDirection, EditUnit, Input, Key, KeyCode, Modifiers, NamedKey, Point,
    Text, TextCommand, TextEntry, TextInput, Utf16Range, WheelPhase,
};

const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const CLICK_FOCUS: NodeFlags = NodeFlags::CLICK_FOCUS;
const BLUR_OUTSIDE: NodeFlags = NodeFlags::BLUR_OUTSIDE;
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

/// A field: it takes pointer-down focus and pointer input, and handles nothing.
fn field() -> As {
    how(FOCUSABLE | CLICK_FOCUS | POINTER, false)
}

/// `key` pressed with `modifiers`; returns the log.
fn press(w: &mut Win, key: Key, modifiers: Modifiers) -> Vec<String> {
    let text = match key {
        Key::Character(c) => w.pending.text(c.encode_utf8(&mut [0; 4])),
        _ => Text::EMPTY,
    };
    w.send(&[Input::Key {
        key,
        code: None,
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
    // A card that takes click focus but no pointer input; in it a button
    // that takes pointer input but not click focus, and a field.
    let card = w.add(
        root,
        "card",
        [100.0, 100.0, 300.0, 300.0],
        how(FOCUSABLE | CLICK_FOCUS, false),
    );
    w.add(card, "button", [10.0, 10.0, 50.0, 50.0], HANDLES);
    let field = w.add(
        card,
        "field",
        [100.0, 10.0, 100.0, 30.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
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
        code: None,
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
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let (space, enter) = (Key::Named(NamedKey::Space), Key::Named(NamedKey::Enter));
    let blur = Input::Blur {
        stamp: stamp(),
        cause: BlurCause::Elsewhere,
    };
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

/// A key's hold stays with the node that handled its first down: once focus
/// moves away, repeats are dropped (neither the new focus nor the old holder
/// hears them) and blur still cancels the first node. A fresh press no node
/// handles ends an earlier hold whose release never came.
#[test]
fn a_repeat_moves_no_hold_and_an_unhandled_press_ends_one() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    let other = w.add(
        root,
        "other",
        [200.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER | KEYS, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let space = Key::Named(NamedKey::Space);
    let blur = Input::Blur {
        stamp: stamp(),
        cause: BlurCause::Elsewhere,
    };
    w.send(&[key_at(space, true, false)]);
    click(&mut w, 210.0, 10.0);
    assert_eq!(w.phases.focused(), Some(other));
    let repeat = w.send(&[key_at(space, true, true)]);
    assert!(
        repeat.is_empty(),
        "repeat dropped once holder lost focus: {repeat:?}"
    );
    assert_eq!(w.send(&[blur]), ["button cancel"], "the first down's node");
    w.send(&[key_at(space, false, false)]);
    w.send(&[key_at(space, true, false)]);
    assert_eq!(w.phases.keys_held().0, 1, "other holds it");
    w.phases.lease().body_mut::<Pad>(other).unwrap().handles = false;
    w.send(&[key_at(space, true, false)]);
    assert_eq!(
        w.phases.keys_held().0,
        1,
        "a fresh press no node handled is kept as Nobody"
    );
    assert!(w.send(&[blur]).is_empty(), "Nobody gets no cancel on blur");
    assert_eq!(w.phases.keys_held().0, 0, "blur drops Nobody");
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
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    let other = w.add(
        root,
        "other",
        [200.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    let space = Key::Named(NamedKey::Space);
    w.send(&[
        key_at(space, true, false),
        Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        },
    ]);
    click(&mut w, 10.0, 10.0);
    assert!(w.send(&[key_at(space, true, true)]).is_empty(), "swallowed");
    w.phases.lease().focus(Some(other));
    assert_eq!(
        Win::only(&w.send(&[]), "gained"),
        ["other gained Program hidden @200 0"]
    );
}

/// The keys held never outgrow their list: past eight, the oldest goes,
/// so its entry is no longer held (and its unrecorded release reaches no
/// node: a release pairs only with a recorded press). A fresh press of a key still held (its release was
/// lost) makes it the newest, and the blurred entries go first.
#[test]
fn the_keys_held_keep_to_their_list() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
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
    assert_eq!(
        w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }]),
        ["button cancel"]
    );
    // 'b' was evicted before blur: its unrecorded release reaches no node
    // and leaves the 8 blurred entries intact.
    assert!(w.send(&[key_at(keys[1], false, false)]).is_empty());
    assert_eq!(w.phases.keys_held().0, 8, "the oldest ('b') already went");
    // 'a' was refreshed before 'i', so it stayed and its release removes
    // its blurred entry (swallowed).
    let a = w.send(&[key_at(keys[0], false, false)]);
    assert!(a.is_empty(), "the one pressed again stayed: {a:?}");
    assert_eq!(w.phases.keys_held().0, 7, "'a' was removed on release");
    for key in ['j', 'k', 'l'].map(Key::Character) {
        w.send(&[key_at(key, true, false)]);
    }
    assert_eq!(w.phases.keys_held(), (8, capacity), "no growth");
    // Blurred entries 'c' and 'd' went first when 'j', 'k', 'l' pushed;
    // releasing evicted 'c' does not shrink the list, while releasing still-
    // blurred 'e' removes it and releasing held 'j' reaches `button`.
    assert!(w.send(&[key_at(keys[2], false, false)]).is_empty());
    assert_eq!(w.phases.keys_held().0, 8, "blurred 'c' evicted first");
    assert!(w.send(&[key_at(keys[4], false, false)]).is_empty());
    assert_eq!(w.phases.keys_held().0, 7, "blurred 'e' still tracked");
    assert_eq!(
        w.send(&[key_at(Key::Character('j'), false, false)]),
        [r#"button key Character('j') "" @0 0"#],
        "held 'j' still releases to its holder"
    );
}

/// `key` at the keyboard's `code` going down or up, with no text.
fn key_on(key: Key, code: u16, pressed: bool) -> Input {
    Input::Key {
        key,
        code: Some(KeyCode(code)),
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
/// Without a code they pair by the logical key, so they do not.
#[test]
fn a_key_let_go_under_another_name_ends_its_hold() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(
        root,
        "button",
        [0.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(button));
    let (upper, lower) = (Key::Character('A'), Key::Character('a'));
    let blur = Input::Blur {
        stamp: stamp(),
        cause: BlurCause::Elsewhere,
    };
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
    assert_eq!(w.phases.keys_held().0, 1, "no code: 'a' is not 'A'");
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
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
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
        w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }]),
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
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    let other = w.add(
        root,
        "other",
        [200.0, 0.0, 100.0, 100.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER | KEYS, true),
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
        let blur = w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }]);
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
        how(FOCUSABLE | CLICK_FOCUS | KEYS | POINTER, false),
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

/// A captor's key handler may release its own capture (F-494 addendum):
/// a grip that cancels a drag on Esc calls `EventCx::release`, ending the
/// capture so the next move goes to the hover target instead. Control: a
/// non-captor's key handler calling `EventCx::release` cannot end another
/// node's capture.
#[test]
fn a_keys_captors_key_handler_may_release_its_own_capture() {
    let esc = Key::Named(NamedKey::Escape);
    let a = Key::Character('a');
    let mut w = Win::new();
    let root = w.root();
    let field = w.add(root, "field", [0.0, 0.0, 100.0, 30.0], field());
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
        pad.passes = "key Character('a')";
        pad.releases_on = "key Named(Escape)";
        lease.body_mut::<Pad>(field).unwrap().releases_on = "key Character('a')";
    }
    w.frame();
    click(&mut w, 10.0, 10.0);
    w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
    assert_eq!(w.phases.captor(), Some(grip));
    // Non-captor (`field`) asking to release on 'a' does not end `grip`'s capture.
    assert_eq!(
        press(&mut w, a, Modifiers::NONE),
        [
            r#"grip key Character('a') "a" @200 200"#,
            r#"field key Character('a') "a" @0 0"#,
        ]
    );
    assert_eq!(
        w.phases.captor(),
        Some(grip),
        "non-captor cannot release another node's capture"
    );
    // Captor (`grip`) releasing on Esc ends its own capture cleanly.
    assert_eq!(
        press(&mut w, esc, Modifiers::NONE),
        [r#"grip key Named(Escape) "" @200 200"#]
    );
    assert_eq!(w.phases.captor(), None, "captor released its own capture");
    assert_eq!(w.send(&[mv(240.0, 210.0)]), ["grip move 40 10"]);
    assert_eq!(
        w.send(&[mv(10.0, 10.0)]),
        ["grip leave", "field enter", "field move 10 10"]
    );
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
    // The pointer is over the grip: it hears its `Leave` after the key
    // that unmounted it.
    assert_eq!(
        press(&mut w, esc, Modifiers::NONE),
        [r#"grip key Named(Escape) "" @200 200"#, "grip leave"]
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
    assert_eq!(
        w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }]),
        ["grip cancel"]
    );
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

/// Keep Tab's place as a pop-up's close that gave the focus to no node
/// does ([`Tree::keep_tab_place`]): `node`'s place, taken before `gone`
/// (`node` or an ancestor of it) unmounts.
fn keep_place(w: &mut Win, node: NodeId, gone: Option<NodeId>) {
    w.phases.tree.overlay.get_or_insert_with(Box::default);
    let place = super::popups::TabPlace::of(&w.phases.tree.table, node);
    if let Some(gone) = gone {
        w.phases.lease().unmount(gone).expect("mounted");
    }
    w.phases.tree.keep_tab_place(None, None, Some(place));
}

/// Tab (Shift-Tab with `back`) from no focus; the focus it lands on,
/// cleared again by the app, which drops the place.
fn tab_from_nowhere(w: &mut Win, back: bool) -> Option<NodeId> {
    assert_eq!(w.phases.focused(), None);
    let modifiers = if back {
        Modifiers::SHIFT
    } else {
        Modifiers::NONE
    };
    press(w, TAB, modifiers);
    let to = w.phases.focused();
    w.phases.lease().focus(None);
    w.send(&[]);
    to
}

/// With no focus, Tab counts from the place a pop-up's close kept: from
/// its node, as if it held the focus, while that node is mounted; else
/// from the gap the place's nearest gone level left under the nearest one
/// mounted: forward from the node before it (the previous sibling's last
/// descendant, or the parent when the gap was its first child), back from
/// the node after it (what follows a parent whose last child it was; at
/// the root's end, the last stop). A close with no place keeps one; a
/// focus on a node drops it, and a place in another root than the one Tab
/// starts in is passed over.
#[test]
fn with_no_focus_tab_counts_from_a_kept_place() {
    let mut win = Win::new();
    let root = win.root();
    let first = win.add(root, "a", [0.0, 0.0, 50.0, 50.0], field());
    let left = win.add(root, "left", [100.0, 0.0, 100.0, 50.0], PLAIN);
    let in_left = win.add(left, "b", [0.0, 0.0, 50.0, 50.0], field());
    let left_end = win.add(left, "x", [50.0, 0.0, 50.0, 50.0], PLAIN);
    let mid = win.add(root, "y", [200.0, 0.0, 50.0, 50.0], PLAIN);
    let right = win.add(root, "right", [300.0, 0.0, 100.0, 50.0], PLAIN);
    let right_first = win.add(right, "z", [0.0, 0.0, 50.0, 50.0], PLAIN);
    let in_right = win.add(right, "c", [50.0, 0.0, 50.0, 50.0], field());
    let last_stop = win.add(root, "d", [400.0, 0.0, 50.0, 50.0], field());
    let tail = win.add(root, "e", [500.0, 0.0, 50.0, 50.0], PLAIN);
    win.frame();
    assert_eq!(
        tab_from_nowhere(&mut win, false),
        Some(first),
        "control: none kept"
    );
    assert_eq!(
        tab_from_nowhere(&mut win, true),
        Some(last_stop),
        "control: none kept"
    );
    for back in [false, true] {
        keep_place(&mut win, mid, None);
        let to = tab_from_nowhere(&mut win, back);
        assert_eq!(
            to,
            Some(if back { in_left } else { in_right }),
            "a node, back {back}"
        );
    }
    // A close after it with no place keeps it; one with no place taken
    // (its pop-up took no focus) counts from its return target.
    keep_place(&mut win, mid, None);
    win.phases.tree.keep_tab_place(None, None, None);
    assert_eq!(tab_from_nowhere(&mut win, false), Some(in_right), "kept");
    win.phases.tree.keep_tab_place(Some(mid), None, None);
    assert_eq!(
        tab_from_nowhere(&mut win, true),
        Some(in_left),
        "its return target"
    );
    // The last child of `left` goes: forward from `left`'s last
    // descendant, back from what follows `left`.
    let place = super::popups::TabPlace::of(&win.phases.tree.table, left_end);
    win.phases.lease().unmount(left_end).expect("mounted");
    for back in [false, true] {
        win.phases.tree.keep_tab_place(None, None, Some(place));
        let to = tab_from_nowhere(&mut win, back);
        assert_eq!(
            to,
            Some(if back { in_left } else { in_right }),
            "a last child, back {back}"
        );
    }
    // Between `left` and `right`: forward from `left`'s last descendant.
    keep_place(&mut win, mid, Some(mid));
    assert_eq!(tab_from_nowhere(&mut win, false), Some(in_right), "past b");
    // The first child of `right`: forward from `right`.
    keep_place(&mut win, right_first, Some(right_first));
    assert_eq!(
        tab_from_nowhere(&mut win, false),
        Some(in_right),
        "from its parent"
    );
    // The root's last child: back from its end.
    keep_place(&mut win, tail, Some(tail));
    assert_eq!(
        tab_from_nowhere(&mut win, true),
        Some(last_stop),
        "the root's end"
    );
    // `c` goes with its parent: the gap `right` left, in the root.
    let place = super::popups::TabPlace::of(&win.phases.tree.table, in_right);
    win.phases.lease().unmount(right).expect("mounted");
    for back in [false, true] {
        win.phases.tree.keep_tab_place(None, None, Some(place));
        let to = tab_from_nowhere(&mut win, back);
        assert_eq!(
            to,
            Some(if back { in_left } else { last_stop }),
            "a level up, back {back}"
        );
    }
    // A focus on a node drops the place: that node gone, the focus is
    // nowhere again, and Tab starts at the first stop.
    keep_place(&mut win, left, None);
    win.phases.lease().focus(Some(last_stop));
    win.send(&[]);
    assert_eq!(win.phases.focused(), Some(last_stop), "control");
    win.phases.lease().unmount(last_stop).expect("mounted");
    win.frame();
    win.phases.rehover(win.now);
    assert_eq!(tab_from_nowhere(&mut win, false), Some(first), "dropped");
    // A root that takes the keys, mounted since: Tab starts in it.
    let keys = win.add_root("keys", how(KEYS, false));
    let in_keys = win.add(keys, "k", [0.0, 600.0, 50.0, 50.0], field());
    win.frame();
    keep_place(&mut win, in_left, None);
    assert_eq!(
        tab_from_nowhere(&mut win, false),
        Some(in_keys),
        "passed over"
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
    // The hovered field hears its `Leave` first.
    assert_eq!(
        w.take(),
        ["field leave", "card gained Program hidden @100 100"]
    );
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
/// `FocusLost` and no fallback, after the hovered node that unmounted
/// hears its `Leave`.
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
    assert_eq!(w.send(&[]), ["fa leave", "fc gained Program hidden @0 80"]);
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
        code: None,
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
        code: None,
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

/// F-494 (MT-D2 §6.4a): a focused route node handles a press, then
/// mid-press focus moves to another field, is cleared by an outside press
/// (`BLUR_OUTSIDE`), is cleared by `Lease::focus(None)` from outside a
/// handler, or a `KEYS` overlay root mounts: repeats type nothing anywhere
/// (neither in the new focus nor in the old holder) while the release still
/// reaches the first node.
#[test]
fn held_press_owns_repeats_and_release_across_focus_changes() {
    let key_a = Key::Character('a');
    let a_key = |w: &mut Win, pressed: bool, repeat: bool| {
        let text = if pressed {
            w.pending.text("a")
        } else {
            Text::EMPTY
        };
        Input::Key {
            key: key_a,
            code: Some(KeyCode::KEY_A),
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
            text,
            command: None,
            stamp: stamp(),
        }
    };

    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let f1 = w.add(
        root,
        "f1",
        [0.0, 0.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | BLUR_OUTSIDE | POINTER, true),
    );
    let f2 = w.add(
        root,
        "f2",
        [0.0, 40.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    w.frame();

    // 1. Focus moves mid-press from f1 to f2: repeat drops everywhere, release reaches f1.
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(f1));
    let down = a_key(&mut w, true, false);
    assert_eq!(w.send(&[down]), [r#"f1 key Character('a') "a" @0 0"#]);
    click(&mut w, 10.0, 50.0);
    assert_eq!(w.phases.focused(), Some(f2));
    let rep = a_key(&mut w, true, true);
    assert!(w.send(&[rep]).is_empty(), "repeat dropped after focus move");
    let up = a_key(&mut w, false, false);
    assert_eq!(
        w.send(&[up]),
        [r#"f1 key Character('a') "" @0 0"#],
        "release still reaches f1"
    );

    // 2. Focus cleared mid-press by an outside click on empty space (`BLUR_OUTSIDE`).
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(f1));
    let down = a_key(&mut w, true, false);
    w.send(&[down]);
    click(&mut w, 500.0, 500.0);
    assert_eq!(w.phases.focused(), None, "BLUR_OUTSIDE cleared focus");
    let rep = a_key(&mut w, true, true);
    assert!(
        w.send(&[rep]).is_empty(),
        "repeat dropped after BLUR_OUTSIDE clear"
    );
    let up = a_key(&mut w, false, false);
    assert_eq!(
        w.send(&[up]),
        [r#"f1 key Character('a') "" @0 0"#],
        "release still reaches f1 after outside blur"
    );

    // 3. Focus cleared mid-press by `Lease::focus(None)` from outside a handler.
    click(&mut w, 10.0, 10.0);
    let down = a_key(&mut w, true, false);
    w.send(&[down]);
    w.phases.lease().focus(None);
    let rep = a_key(&mut w, true, true);
    assert_eq!(
        w.send(&[rep]),
        ["f1 lost @0 0"],
        "Lease::focus(None) lands first; repeat dropped everywhere"
    );
    assert_eq!(w.phases.focused(), None);
    let up = a_key(&mut w, false, false);
    assert_eq!(
        w.send(&[up]),
        [r#"f1 key Character('a') "" @0 0"#],
        "release still reaches f1 after Lease::focus(None)"
    );

    // 4. Overlay root with `KEYS` mounts mid-press: release still reaches f1.
    click(&mut w, 10.0, 10.0);
    let down = a_key(&mut w, true, false);
    w.send(&[down]);
    let overlay = w.add_root("overlay", how(NodeFlags::OVERLAY | KEYS | POINTER, true));
    w.frame();
    let up = a_key(&mut w, false, false);
    assert_eq!(
        w.send(&[up]),
        [r#"f1 key Character('a') "" @0 0"#],
        "release still reaches f1 even after KEYS overlay mounts"
    );
    w.phases.lease().unmount(overlay).unwrap();
    w.frame();
}

/// MT-D2 §6.4a: an unhandled Tab held down cycles focus across repeats while
/// its release reaches no node; a handled Tab's repeats go to its holder and
/// never cycle focus.
#[test]
fn held_tab_repeats_cycle_only_when_unhandled() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let f1 = w.add(
        root,
        "f1",
        [0.0, 0.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, false),
    );
    let f2 = w.add(
        root,
        "f2",
        [0.0, 40.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, false),
    );
    w.frame();

    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(f1));
    w.send(&[key_at(TAB, true, false)]);
    assert_eq!(w.phases.focused(), Some(f2), "initial Tab moves to f2");
    w.send(&[key_at(TAB, true, true)]);
    assert_eq!(w.phases.focused(), Some(f1), "Tab repeat wraps to f1");
    w.send(&[key_at(TAB, true, true)]);
    assert_eq!(w.phases.focused(), Some(f2), "Tab repeat cycles again");
    assert!(
        w.send(&[key_at(TAB, false, false)]).is_empty(),
        "unhandled Tab release reaches no node"
    );

    // Control: a handled Tab's repeat goes to its holder and does NOT cycle focus.
    w.phases.lease().body_mut::<Pad>(f2).unwrap().handles = true;
    assert_eq!(
        w.send(&[key_at(TAB, true, false)]),
        [r#"f2 key Named(Tab) "" @0 40"#]
    );
    assert_eq!(w.phases.focused(), Some(f2));
    assert_eq!(
        w.send(&[key_at(TAB, true, true)]),
        [r#"f2 key Named(Tab) "" @0 40"#]
    );
    assert_eq!(w.phases.focused(), Some(f2), "handled Tab never cycles");
    assert_eq!(
        w.send(&[key_at(TAB, false, false)]),
        [r#"f2 key Named(Tab) "" @0 40"#]
    );
}

/// A held key's repeats go to its holder or nowhere (MT-D2 §3.1): when a
/// node handles a `Tab` press
/// and unmounts itself in the press handler (Case A), or unmounts mid-hold
/// (Case B), repeats of that held `Tab` are swallowed and NEVER leak into
/// `self.tab(...)` focus cycling; release clears the tombstone cleanly.
#[test]
fn handled_tab_whose_holder_unmounts_never_leaks_repeats_to_focus_cycle() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let f1 = w.add(
        root,
        "f1",
        [0.0, 0.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, false),
    );
    let f2 = w.add(
        root,
        "f2",
        [0.0, 30.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, false),
    );
    let popup_a = w.add(
        root,
        "popup_a",
        [0.0, 60.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    let popup_b = w.add(
        root,
        "popup_b",
        [0.0, 90.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    w.phases
        .lease()
        .body_mut::<Pad>(popup_a)
        .unwrap()
        .unmounts_on = ("key Named(Tab)", Some(popup_a));
    w.frame();

    // Case A: popup_a handles Tab press and unmounts itself inside the handler.
    click(&mut w, 10.0, 70.0);
    assert_eq!(w.phases.focused(), Some(popup_a));
    // The click left the pointer over popup_a: it hears its `Leave` after
    // the press that unmounted it.
    assert_eq!(
        w.send(&[key_at(TAB, true, false)]),
        [r#"popup_a key Named(Tab) "" @0 60"#, "popup_a leave"]
    );
    assert_eq!(w.phases.keys_held().0, 1, "tombstone kept until release");
    assert!(
        w.send(&[key_at(TAB, true, true)]).is_empty(),
        "repeat #1 after self-unmount does not cycle focus"
    );
    assert_eq!(w.phases.focused(), None);
    assert!(
        w.send(&[key_at(TAB, true, true)]).is_empty(),
        "repeat #2 after self-unmount does not cycle focus"
    );
    assert_eq!(w.phases.focused(), None);
    assert!(w.send(&[key_at(TAB, false, false)]).is_empty());
    assert_eq!(w.phases.keys_held().0, 0, "release clears Case A tombstone");

    // Case B: popup_b handles Tab press, then unmounts mid-hold while Tab stays down.
    click(&mut w, 10.0, 100.0);
    assert_eq!(w.phases.focused(), Some(popup_b));
    assert_eq!(
        w.send(&[key_at(TAB, true, false)]),
        [r#"popup_b key Named(Tab) "" @0 90"#]
    );
    w.phases.lease().unmount(popup_b).unwrap();
    w.frame();
    // The pointer is over popup_b: its `Leave` at the repeat's check is
    // all the repeat delivers.
    assert_eq!(
        w.send(&[key_at(TAB, true, true)]),
        ["popup_b leave"],
        "repeat #1 after mid-hold unmount does not cycle focus"
    );
    assert_eq!(w.phases.focused(), None);
    assert_eq!(w.phases.keys_held().0, 1, "tombstone kept after repeat #1");
    assert!(
        w.send(&[key_at(TAB, true, true)]).is_empty(),
        "repeat #2 after mid-hold unmount does not cycle focus"
    );
    assert_eq!(w.phases.focused(), None);
    assert!(w.send(&[key_at(TAB, false, false)]).is_empty());
    assert_eq!(w.phases.keys_held().0, 0, "release clears Case B tombstone");

    // Control: a fresh unhandled Tab afterwards still cycles focus f1 -> f2.
    w.send(&[key_at(TAB, true, false)]);
    assert_eq!(w.phases.focused(), Some(f1));
    w.send(&[key_at(TAB, true, true)]);
    assert_eq!(w.phases.focused(), Some(f2));
    w.send(&[key_at(TAB, false, false)]);
}

/// MT-D2 §6.4a: with no focus, a `KEYS` root handles a Down press
/// and receives its repeats and release; when a field in ANOTHER root takes
/// focus mid-press, the old root gets the release only and the new field
/// hears no repeat; when a field INSIDE that same root takes focus instead,
/// the root stays on the focus path and keeps its repeats.
#[test]
fn no_focus_key_root_holder_repeat_and_release_rules() {
    let down_key = Key::Named(NamedKey::ArrowDown);
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    w.phases.lease().body_mut::<Pad>(root).unwrap().handles = true;
    let inner = w.add(root, "inner", [0.0, 0.0, 100.0, 20.0], field());
    let other_root = w.add_root("other_root", PLAIN);
    let foreign = w.add(other_root, "foreign", [200.0, 0.0, 100.0, 20.0], field());
    w.frame();
    assert_eq!(w.phases.focused(), None);

    // 1. With no focus, `root` (the key root) gets press, repeat, and release.
    assert_eq!(
        w.send(&[key_at(down_key, true, false)]),
        [r#"root key Named(ArrowDown) "" @0 0"#]
    );
    assert_eq!(
        w.send(&[key_at(down_key, true, true)]),
        [r#"root key Named(ArrowDown) "" @0 0"#],
        "key root receives repeats while no focus"
    );
    assert_eq!(
        w.send(&[key_at(down_key, false, false)]),
        [r#"root key Named(ArrowDown) "" @0 0"#]
    );

    // 2. Focus moves to `foreign` in ANOTHER root mid-press: repeat dropped,
    //    `foreign` hears nothing, release reaches `root`.
    w.send(&[key_at(down_key, true, false)]);
    w.phases.lease().focus(Some(foreign));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(foreign));
    assert!(
        w.send(&[key_at(down_key, true, true)]).is_empty(),
        "foreign focus drops old root's repeat and hears none"
    );
    assert_eq!(
        w.send(&[key_at(down_key, false, false)]),
        [r#"root key Named(ArrowDown) "" @0 0"#],
        "release still reaches old root"
    );

    // 3. Focus moves to `inner` INSIDE `root` mid-press: `root` stays on the
    //    focus path (`KEYS` ancestor) and keeps its repeats + release.
    w.phases.lease().focus(None);
    w.send(&[]);
    assert_eq!(w.phases.focused(), None);
    w.send(&[key_at(down_key, true, false)]);
    w.phases.lease().focus(Some(inner));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(inner));
    assert_eq!(
        w.send(&[key_at(down_key, true, true)]),
        [r#"root key Named(ArrowDown) "" @0 0"#],
        "root stays on focus path and keeps its repeats"
    );
    assert_eq!(
        w.send(&[key_at(down_key, false, false)]),
        [r#"root key Named(ArrowDown) "" @0 0"#]
    );
}

/// MT-D2 §6.4a: orphan releases with no recorded press reach no
/// node; unmounted press holders get no repeat or release; a `KEYS` captor
/// no longer intercepts the rest of a press another node handled, while
/// modifier down AND up edges still take the route to a `KEYS` captor.
#[test]
fn orphan_releases_unmounted_holders_and_modifier_edges() {
    let a = Key::Character('a');
    let shift = Key::Named(NamedKey::Shift);
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let f1 = w.add(
        root,
        "f1",
        [0.0, 0.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    let grip = w.add(
        root,
        "grip",
        [200.0, 200.0, 50.0, 50.0],
        how(KEYS | POINTER, true),
    );
    w.phases.lease().body_mut::<Pad>(grip).unwrap().drags = true;
    w.frame();
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(f1));

    // Orphan release with no recorded press reaches no node.
    assert!(
        w.send(&[key_at(a, false, false)]).is_empty(),
        "orphan release reaches no node"
    );

    // f1 handles 'a', then grip captures mid-press:
    // - grip hears Shift down AND Shift up (modifier edges take the route),
    // - grip does NOT hear 'a' repeat or 'a' release (direct to f1, F-494).
    assert_eq!(
        w.send(&[key_at(a, true, false)]),
        [r#"f1 key Character('a') "" @0 0"#]
    );
    w.send(&[down(210.0, 210.0), mv(230.0, 210.0)]);
    assert_eq!(w.phases.captor(), Some(grip));
    assert_eq!(
        w.send(&[key_at(shift, true, false), key_at(shift, false, false)]),
        [
            r#"grip key Named(Shift) "" @200 200"#,
            r#"grip key Named(Shift) "" @200 200"#,
        ],
        "modifier down and up both reach KEYS captor"
    );
    assert_eq!(
        w.send(&[key_at(a, true, true), key_at(a, false, false)]),
        [
            r#"f1 key Character('a') "" @0 0"#,
            r#"f1 key Character('a') "" @0 0"#,
        ],
        "captor does not intercept rest of f1's held press"
    );
    w.send(&[up(230.0, 210.0)]);

    // Holder unmounted mid-press: repeat and release reach no node.
    w.send(&[key_at(a, true, false)]);
    w.phases.lease().unmount(f1).unwrap();
    assert!(
        w.send(&[key_at(a, true, true), key_at(a, false, false)])
            .is_empty(),
        "unmounted holder's repeats and release reach no node"
    );
}

/// MT-D2 §6.4a: `CLICK_FOCUS` gates pointer-down focus (so a
/// `FOCUSABLE`-only control leaves focus untouched while Tab still reaches
/// it, and clicking a button inside a `CLICK_FOCUS` table focuses the
/// table); `BLUR_OUTSIDE` clears focus on outside clicks (empty space or
/// non-`CLICK_FOCUS` controls) while keeping focus on clicks inside its own
/// subtree (stepper); both flags are dynamic across `set_flags` (reconcile).
#[test]
fn click_focus_and_blur_outside_and_dynamic_flags() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();

    // Entry field with a non-CLICK_FOCUS stepper child inside its subtree.
    let entry = w.add(
        root,
        "entry",
        [0.0, 0.0, 140.0, 30.0],
        how(FOCUSABLE | CLICK_FOCUS | BLUR_OUTSIDE | POINTER, false),
    );
    let _stepper = w.add(
        entry,
        "stepper",
        [110.0, 0.0, 30.0, 30.0],
        how(POINTER, true),
    );

    // Plain FOCUSABLE button (no CLICK_FOCUS).
    let btn = w.add(
        root,
        "btn",
        [0.0, 50.0, 100.0, 30.0],
        how(FOCUSABLE | POINTER, true),
    );

    // Table with a FOCUSABLE-only button child inside it; table starts
    // without CLICK_FOCUS (NavKeys::NONE), then gains CLICK_FOCUS dynamically.
    let table = w.add(
        root,
        "table",
        [0.0, 100.0, 200.0, 60.0],
        how(FOCUSABLE | POINTER, false),
    );
    let _row_btn = w.add(
        table,
        "row_btn",
        [10.0, 10.0, 80.0, 30.0],
        how(FOCUSABLE | POINTER, true),
    );

    // Plain text field without BLUR_OUTSIDE initially; gains it dynamically.
    let plain_field = w.add(
        root,
        "plain_field",
        [0.0, 180.0, 140.0, 30.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, false),
    );
    // Node with CLICK_FOCUS alone (not FOCUSABLE): never takes focus.
    let _click_only = w.add(
        root,
        "click_only",
        [250.0, 0.0, 80.0, 30.0],
        how(CLICK_FOCUS | POINTER, false),
    );
    w.frame();

    // Clicking FOCUSABLE-only button or CLICK_FOCUS-only node focuses nothing.
    click(&mut w, 10.0, 60.0);
    assert_eq!(w.phases.focused(), None);
    click(&mut w, 260.0, 10.0);
    assert_eq!(w.phases.focused(), None);

    // Tab still reaches every FOCUSABLE control (including btn).
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(entry));
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(btn));

    // Clicking plain_field focuses it; clicking btn or empty space preserves it.
    click(&mut w, 10.0, 190.0);
    assert_eq!(w.phases.focused(), Some(plain_field));
    click(&mut w, 10.0, 60.0);
    assert_eq!(w.phases.focused(), Some(plain_field));
    click(&mut w, 600.0, 600.0);
    assert_eq!(w.phases.focused(), Some(plain_field));

    // Dynamically enable BLUR_OUTSIDE on plain_field (reconcile to entry mode).
    w.phases
        .lease()
        .set_flags(
            plain_field,
            FOCUSABLE | CLICK_FOCUS | BLUR_OUTSIDE | POINTER,
        )
        .unwrap();
    click(&mut w, 600.0, 600.0);
    assert_eq!(w.phases.focused(), None);

    // Entry field: own stepper keeps focus; outside btn blurs BEFORE down delivery.
    click(&mut w, 10.0, 10.0);
    assert_eq!(w.phases.focused(), Some(entry));
    click(&mut w, 120.0, 10.0);
    assert_eq!(w.phases.focused(), Some(entry));
    let log = click(&mut w, 10.0, 60.0);
    assert_eq!(w.phases.focused(), None);
    let lost_idx = log
        .iter()
        .position(|s| s.starts_with("entry lost"))
        .unwrap();
    let down_idx = log.iter().position(|s| s.starts_with("btn down")).unwrap();
    assert!(lost_idx < down_idx, "FocusLost before down: {log:?}");

    // NavKeys::NONE table blurs entry without taking focus; dynamic CLICK_FOCUS
    // lets a click on its row button focus the table.
    click(&mut w, 10.0, 10.0);
    click(&mut w, 20.0, 120.0);
    assert_eq!(w.phases.focused(), None);
    w.phases
        .lease()
        .set_flags(table, FOCUSABLE | CLICK_FOCUS | POINTER)
        .unwrap();
    click(&mut w, 20.0, 120.0);
    assert_eq!(w.phases.focused(), Some(table));
}

/// Only a primary down outside a `BLUR_OUTSIDE` focus clears it (MT-D2
/// §3.2): a secondary (two-finger) down opens a context menu, and AppKit
/// never moves the first responder for it. So every other button keeps the
/// entry field's focus, on empty space and on a control that takes no click
/// focus, and the field gets no `FocusLost`. The control: a primary down on
/// the same spots clears it.
#[test]
fn only_a_primary_down_outside_clears_an_entry_focus() {
    let mut w = Win::new();
    let root = w.root();
    let entry = w.add(
        root,
        "entry",
        [0.0, 0.0, 140.0, 30.0],
        how(FOCUSABLE | CLICK_FOCUS | BLUR_OUTSIDE | POINTER, false),
    );
    let _btn = w.add(
        root,
        "btn",
        [0.0, 50.0, 100.0, 30.0],
        how(FOCUSABLE | POINTER, true),
    );
    w.frame();
    let outside = [(600.0, 600.0), (10.0, 60.0)];
    for button in [
        Button::Secondary,
        Button::Middle,
        Button::Back,
        Button::Forward,
        Button::Other(7),
    ] {
        for (x, y) in outside {
            click(&mut w, 10.0, 10.0);
            assert_eq!(w.phases.focused(), Some(entry));
            let at = Point::new(x, y);
            let log = w.send(&[
                Input::Down {
                    button,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: stamp(),
                },
                Input::Up {
                    button,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: stamp(),
                },
            ]);
            assert_eq!(
                w.phases.focused(),
                Some(entry),
                "{button:?} at ({x}, {y}): {log:?}"
            );
            assert!(
                !log.iter().any(|line| line.starts_with("entry lost")),
                "{button:?} at ({x}, {y}): {log:?}"
            );
        }
    }
    for (x, y) in outside {
        click(&mut w, 10.0, 10.0);
        assert_eq!(w.phases.focused(), Some(entry));
        click(&mut w, x, y);
        assert_eq!(
            w.phases.focused(),
            None,
            "the primary control at ({x}, {y})"
        );
    }
}

/// Walking `focus_path` in place lazily refreshes cached hop origins after
/// a layout move so key handlers always see up-to-date window coordinates.
#[test]
fn in_place_focus_path_refreshes_origins_after_move() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let panel = w.add(root, "panel", [10.0, 20.0, 200.0, 100.0], how(KEYS, false));
    let fd = w.add(panel, "field", [5.0, 5.0, 100.0, 20.0], field());
    w.frame();
    click(&mut w, 20.0, 30.0);
    assert_eq!(w.phases.focused(), Some(fd));
    assert_eq!(
        press(&mut w, Key::Character('x'), Modifiers::NONE),
        [
            r#"field key Character('x') "x" @15 25"#,
            r#"panel key Character('x') "x" @10 20"#,
            r#"root key Character('x') "x" @0 0"#,
        ]
    );
    // Move `panel` from (10, 20) to (100, 200) and run a frame (no rehover!).
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[0] = [100.0, 200.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    w.frame();
    assert_eq!(
        press(&mut w, Key::Character('x'), Modifiers::NONE),
        [
            r#"field key Character('x') "x" @105 205"#,
            r#"panel key Character('x') "x" @100 200"#,
            r#"root key Character('x') "x" @0 0"#,
        ],
        "cached focus_path origins refreshed in place after Place move"
    );
}

/// A held key's repeat and release go straight to their holder: the focus
/// takes its origin from the focus path's cache, refreshed after a frame
/// that moved it, so its handler sees the window coordinates a fresh
/// press would.
#[test]
fn a_held_keys_repeat_and_release_see_the_focus_moved() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, KEYS).unwrap();
    let panel = w.add(root, "panel", [10.0, 20.0, 200.0, 100.0], how(KEYS, false));
    let fd = w.add(
        panel,
        "field",
        [5.0, 5.0, 100.0, 20.0],
        how(FOCUSABLE | CLICK_FOCUS | POINTER, true),
    );
    w.frame();
    click(&mut w, 20.0, 30.0);
    assert_eq!(w.phases.focused(), Some(fd));
    assert_eq!(
        press(&mut w, Key::Character('x'), Modifiers::NONE),
        [r#"field key Character('x') "x" @15 25"#],
        "the field holds the press"
    );
    // Move `panel` from (10, 20) to (100, 200) and run a frame.
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[0] = [100.0, 200.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    w.frame();
    let held = |w: &mut Win, pressed: bool| {
        let text = if pressed {
            w.pending.text("x")
        } else {
            Text::EMPTY
        };
        w.send(&[Input::Key {
            key: Key::Character('x'),
            code: None,
            pressed,
            repeat: pressed,
            modifiers: Modifiers::NONE,
            text,
            command: None,
            stamp: stamp(),
        }])
    };
    assert_eq!(
        held(&mut w, true),
        [r#"field key Character('x') "x" @105 205"#],
        "the repeat, at the moved origin"
    );
    // Moved back with no key in between: the release refreshes again.
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[0] = [10.0, 20.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    w.frame();
    assert_eq!(
        held(&mut w, false),
        [r#"field key Character('x') "" @15 25"#],
        "the release, at the origin moved back"
    );
}

/// Two scrolls (`outer` holds `inner`), a plain box in the inner one and a
/// button in the box: the button sits at 22 34 in `outer`, at 12 14 in
/// `inner` (F-925).
fn scrolled(w: &mut Win) -> [NodeId; 4] {
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let inner = w.add(outer, "inner", [10.0, 20.0, 200.0, 200.0], scrolls);
    let mid = w.add(inner, "mid", [5.0, 5.0, 150.0, 150.0], PLAIN);
    let button = w.add(mid, "button", [7.0, 9.0, 40.0, 30.0], how(FOCUSABLE, false));
    w.frame();
    [outer, inner, mid, button]
}

/// A key's focus move asks the scrolls around the new focus to show it:
/// nearest first, each in its own coordinates; a node that does not
/// scroll hears nothing; one that answers no passes it on (F-925).
#[test]
fn a_tab_reveals_the_focus_in_the_scrolls_around_it_nearest_first() {
    let mut w = Win::new();
    let [.., button] = scrolled(&mut w);
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [
            "button gained Keyboard visible @22 34",
            "inner reveal 12 14 40x30",
            "outer reveal 22 34 40x30"
        ]
    );
    assert_eq!(w.phases.focused(), Some(button));
}

/// A scroll that shows the rect and hands nothing on ends the walk; one
/// that moved hands on the rect where the moved content holds it, and the
/// walk goes on from its parent with that (F-925).
#[test]
fn a_reveal_stops_at_a_yes_and_goes_on_with_a_rect_handed_on() {
    let mut w = Win::new();
    let [_, inner, ..] = scrolled(&mut w);
    w.phases.lease().body_mut::<Pad>(inner).unwrap().on_reveal = OnReveal::Stop;
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [
            "button gained Keyboard visible @22 34",
            "inner reveal 12 14 40x30"
        ]
    );
    w.phases.lease().focus(None);
    w.send(&[]);
    w.phases.lease().body_mut::<Pad>(inner).unwrap().on_reveal = OnReveal::HandOn([0.0, 50.0]);
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [
            "button gained Keyboard visible @22 34",
            "inner reveal 12 14 40x30",
            "outer reveal 22 -16 40x30"
        ]
    );
}

/// A pointer's focus is under the pointer and a program's stays where it
/// is: neither reveals (F-925).
#[test]
fn a_pointer_focus_and_a_program_focus_reveal_nothing() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y | POINTER, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let field = w.add(outer, "field", [10.0, 10.0, 50.0, 20.0], field());
    assert_ne!(outer, field);
    w.frame();
    let log = click(&mut w, 20.0, 15.0);
    assert!(!log.iter().any(|l| l.contains("reveal")), "{log:?}");
    assert_eq!(w.phases.focused(), Some(field));
    w.phases.lease().focus(None);
    w.send(&[]);
    w.phases.lease().focus(Some(field));
    let log = w.send(&[]);
    assert!(!log.iter().any(|l| l.contains("reveal")), "{log:?}");
    assert_eq!(w.phases.focused(), Some(field));
}

/// A key's focus with no layout yet (it awaits its first) is revealed at
/// the re-test after the frame that lays it out, not before (F-925).
#[test]
fn a_focus_with_no_layout_is_revealed_at_its_first_layout() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    w.frame();
    let button = w.add(
        outer,
        "button",
        [7.0, 9.0, 40.0, 30.0],
        how(FOCUSABLE, false),
    );
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        ["button gained Keyboard visible @0 0"]
    );
    assert_eq!(w.phases.focused(), Some(button));
    w.frame();
    w.phases.rehover(std::time::Instant::now());
    assert_eq!(w.send(&[]), ["outer reveal 7 9 40x30"]);
    w.frame();
    w.phases.rehover(std::time::Instant::now());
    assert!(w.send(&[]).is_empty(), "revealed once");
}

/// A handler's [`EventCx::reveal`] lands once its input is delivered,
/// from its node's parent up, in each scroll's coordinates (F-925).
#[test]
fn a_handlers_reveal_lands_after_its_input_from_its_parent_up() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let inner = w.add(outer, "inner", [10.0, 20.0, 200.0, 200.0], scrolls);
    let mid = w.add(inner, "mid", [5.0, 5.0, 150.0, 150.0], TAKES);
    w.phases.lease().body_mut::<Pad>(mid).unwrap().reveals_on = "down";
    w.frame();
    assert_eq!(
        w.send(&[down(20.0, 30.0)]),
        [
            "mid enter",
            "mid down 5 5",
            "inner reveal 6 7 3x4",
            "outer reveal 16 27 3x4"
        ]
    );
}

/// A reveal a handler asks outside a dispatch's input (here in a program
/// focus's `FocusGained`, which the re-test lands) is walked in that
/// re-test, on its layout, not at the next input (F-925).
#[test]
fn a_reveal_asked_in_a_re_test_is_walked_there() {
    let mut w = Win::new();
    let [.., button] = scrolled(&mut w);
    w.phases.lease().body_mut::<Pad>(button).unwrap().reveals_on = "gained";
    w.phases.lease().focus(Some(button));
    w.phases.rehover(w.now);
    assert_eq!(
        w.take(),
        [
            "button gained Program hidden @22 34",
            "inner reveal 13 16 3x4",
            "outer reveal 23 36 3x4"
        ]
    );
}

/// A hovered node that a focus handler, or a reveal's handler,
/// unmounts in the host's re-test hears its `Leave` in that re-test, also
/// when the re-test has nothing else to do (it ran once since the frame).
#[test]
fn a_hovered_node_a_re_tests_handler_unmounts_hears_leave_there() {
    for reveal in [false, true] {
        let mut w = Win::new();
        let root = w.root();
        let scrolls = how(NodeFlags::SCROLLS_Y, false);
        let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
        let f = w.add(
            outer,
            "f",
            [10.0, 20.0, 100.0, 100.0],
            how(FOCUSABLE, false),
        );
        let row = w.add(root, "row", [400.0, 0.0, 200.0, 50.0], how(POINTER, false));
        {
            let mut lease = w.phases.lease();
            if reveal {
                lease.body_mut::<Pad>(f).unwrap().reveals_on = "gained";
                lease.body_mut::<Pad>(outer).unwrap().unmounts_on = ("reveal", Some(row));
            } else {
                lease.body_mut::<Pad>(f).unwrap().unmounts_on = ("gained", Some(row));
            }
        }
        w.frame();
        w.phases.rehover(w.now);
        w.send(&[mv(410.0, 10.0)]);
        w.phases.lease().focus(Some(f));
        w.phases.rehover(w.now);
        let log = w.take();
        assert_eq!(
            log.last().map(String::as_str),
            Some("row leave"),
            "reveal {reveal}: {log:?}"
        );
    }
}

/// A hovered captor that a re-test's `Reveal` handler unmounts (a
/// key's focus got its first layout) hears its `Leave` in that re-test,
/// though the captor keeps the chain from being tested there.
#[test]
fn a_hovered_captor_a_waiting_reveal_unmounts_hears_leave_in_the_re_test() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let captures = As {
        captures: true,
        ..how(POINTER, true)
    };
    let row = w.add(root, "row", [400.0, 0.0, 200.0, 50.0], captures);
    w.phases.lease().body_mut::<Pad>(outer).unwrap().unmounts_on = ("reveal", Some(row));
    w.frame();
    w.send(&[mv(410.0, 10.0), down(410.0, 10.0)]);
    assert_eq!(
        w.phases.captor(),
        Some(row),
        "control: it holds the pointer"
    );
    w.add(
        outer,
        "button",
        [7.0, 9.0, 40.0, 30.0],
        how(FOCUSABLE, false),
    );
    press(&mut w, TAB, Modifiers::NONE);
    w.frame();
    w.phases.rehover(std::time::Instant::now());
    assert_eq!(w.take(), ["outer reveal 7 9 40x30", "row leave"]);
}

/// A down whose focus move's `FocusLost` handler unmounts hovered
/// nodes under the pointer: they hear their `Leave` before the down goes
/// up the chain to the live node above them.
#[test]
fn a_hovered_node_a_downs_focus_move_unmounts_hears_leave_before_the_down() {
    let mut w = Win::new();
    let root = w.root();
    let top = w.add(root, "top", [0.0, 0.0, 500.0, 500.0], HANDLES);
    let h = w.add(top, "h", [10.0, 10.0, 200.0, 200.0], TAKES);
    w.add(h, "c", [10.0, 10.0, 100.0, 30.0], field());
    let f = w.add(root, "f", [600.0, 0.0, 50.0, 50.0], how(FOCUSABLE, false));
    w.phases.lease().body_mut::<Pad>(f).unwrap().unmounts_on = ("lost", Some(h));
    w.frame();
    w.phases.lease().focus(Some(f));
    w.send(&[mv(25.0, 25.0)]);
    assert_eq!(w.phases.focused(), Some(f), "control");
    assert_eq!(
        w.send(&[down(25.0, 25.0)]),
        ["f lost @600 0", "c leave", "h leave", "top down 25 25"]
    );
}

/// A hovered node that a wheel sequence's `Cancelled` handler
/// unmounts, when a frame hid the sequence's node, hears its `Leave` right
/// after the cancel, before the hidden focus falls (the check after a
/// sequence's cancel).
#[test]
fn a_hovered_node_a_hidden_scrolls_cancel_unmounts_hears_leave_before_the_focus_falls() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(
        root,
        "card",
        [0.0, 0.0, 500.0, 500.0],
        how(FOCUSABLE | KEYS, false),
    );
    let pane = w.add(card, "pane", [0.0, 0.0, 400.0, 400.0], PLAIN);
    let inner = w.add(pane, "field", [10.0, 10.0, 100.0, 30.0], field());
    let list = w.add(pane, "list", [0.0, 100.0, 300.0, 200.0], HANDLES);
    w.phases.lease().body_mut::<Pad>(list).unwrap().unmounts_on = ("wheel 0", Some(list));
    w.frame();
    click(&mut w, 25.0, 25.0);
    assert_eq!(w.phases.focused(), Some(inner));
    w.phases.rehover(w.now);
    w.send(&[mv(150.0, 150.0)]);
    let began = Input::Wheel {
        delta: Point::new(0.0, 1.0),
        phase: WheelPhase::Began,
        stamp: stamp(),
    };
    w.send(&[began]);
    w.take();
    w.hide(card, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    let log = w.take();
    let at = |line: &str| log.iter().position(|l| l.starts_with(line));
    let cancelled = at("list wheel 0").expect("control: the sequence's node hears its cancel");
    assert!(log[cancelled].ends_with("Cancelled"), "control: {log:?}");
    let gained = at("card gained").expect("control: the hidden focus falls");
    assert_eq!(at("list leave"), Some(cancelled + 1), "{log:?}");
    assert!(cancelled + 1 < gained, "{log:?}");
    assert!(!w.phases.hovered().any(|node| node == list), "{log:?}");
}

/// A gone node that asks a reveal in its `Leave` does not take the
/// place of the reveal a live handler asked in the same input.
#[test]
fn a_gone_nodes_reveal_keeps_a_live_ones() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let f = w.add(
        outer,
        "f",
        [10.0, 20.0, 100.0, 100.0],
        how(FOCUSABLE | KEYS, true),
    );
    let row = w.add(root, "row", [400.0, 0.0, 200.0, 50.0], how(POINTER, false));
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(f).unwrap();
        pad.reveals_on = "key";
        pad.unmounts_on = ("key", Some(row));
        lease.body_mut::<Pad>(row).unwrap().reveals_on = "leave";
    }
    w.frame();
    w.phases.lease().focus(Some(f));
    w.phases.rehover(w.now);
    w.send(&[mv(410.0, 10.0)]);
    let log = press(&mut w, Key::Named(NamedKey::Enter), Modifiers::NONE);
    assert!(log.iter().any(|l| l == "row leave"), "{log:?}");
    assert!(
        log.iter().any(|l| l.starts_with("outer reveal")),
        "the live reveal lands: {log:?}"
    );
}

/// A key's focus whose `FocusGained` handler asks to show a part of itself
/// shows that part, not the whole node (F-925).
#[test]
fn a_tab_reveals_the_part_the_focus_handler_names() {
    let mut w = Win::new();
    let [.., button] = scrolled(&mut w);
    w.phases.lease().body_mut::<Pad>(button).unwrap().reveals_on = "gained";
    assert_eq!(
        press(&mut w, TAB, Modifiers::NONE),
        [
            "button gained Keyboard visible @22 34",
            "inner reveal 13 16 3x4",
            "outer reveal 23 36 3x4"
        ]
    );
}

/// A `Reveal` handler cannot move the focus through its lease: not in a
/// key's walk, nor in the walk of a handler's ask (F-925).
#[test]
fn a_reveal_handler_cannot_move_the_focus() {
    let mut w = Win::new();
    let [_, inner, _, button] = scrolled(&mut w);
    let root = w.root();
    let other = w.add(
        root,
        "other",
        [400.0, 400.0, 50.0, 50.0],
        how(FOCUSABLE, false),
    );
    w.frame();
    w.phases
        .lease()
        .body_mut::<Pad>(inner)
        .unwrap()
        .leases_focus = ("reveal", Some(other));
    let log = press(&mut w, TAB, Modifiers::NONE);
    assert!(log.iter().any(|l| l.starts_with("inner reveal")), "{log:?}");
    w.frame();
    w.phases.rehover(w.now);
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(button), "the key's walk");
    w.phases.lease().focus(None);
    w.send(&[]);
    w.phases.lease().body_mut::<Pad>(button).unwrap().reveals_on = "gained";
    w.phases.lease().focus(Some(button));
    w.phases.rehover(w.now);
    let log = w.take();
    assert!(log.iter().any(|l| l.starts_with("inner reveal")), "{log:?}");
    w.frame();
    w.phases.rehover(w.now);
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(button), "an ask's walk");
}

/// A program focus before the frame that lays out a key's focus drops the
/// reveal that waited for it (F-925).
#[test]
fn a_program_focus_drops_a_waiting_reveal() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y, false);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let side = w.add(root, "side", [400.0, 0.0, 300.0, 300.0], scrolls);
    let other = w.add(side, "other", [5.0, 5.0, 40.0, 30.0], how(FOCUSABLE, false));
    w.frame();
    let button = w.add(
        outer,
        "button",
        [7.0, 9.0, 40.0, 30.0],
        how(FOCUSABLE, false),
    );
    press(&mut w, TAB, Modifiers::NONE);
    assert_eq!(w.phases.focused(), Some(button), "no layout yet: it waits");
    w.phases.lease().focus(Some(other));
    w.send(&[]);
    w.frame();
    w.phases.rehover(w.now);
    let log = w.send(&[]);
    assert!(!log.iter().any(|l| l.contains("reveal")), "{log:?}");
    assert_eq!(w.phases.focused(), Some(other));
}

/// An ask whose node is gone by the walk is dropped (F-925).
#[test]
fn a_reveal_from_a_node_gone_by_the_walk_is_dropped() {
    let mut w = Win::new();
    let root = w.root();
    let scrolls = how(NodeFlags::SCROLLS_Y | POINTER, true);
    let outer = w.add(root, "outer", [0.0, 0.0, 300.0, 300.0], scrolls);
    let a = w.add(outer, "a", [10.0, 10.0, 50.0, 50.0], TAKES);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(a).unwrap().reveals_on = "down";
        lease.body_mut::<Pad>(outer).unwrap().unmounts_on = ("down", Some(a));
    }
    w.frame();
    let log = w.send(&[down(20.0, 20.0)]);
    assert!(log.iter().any(|l| l == "outer down 20 20"), "{log:?}");
    assert!(!log.iter().any(|l| l.contains("reveal")), "{log:?}");
}
