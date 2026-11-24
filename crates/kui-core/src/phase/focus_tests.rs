//! Focus and keys: a down's focus, the focus events' order, keys up the
//! focus path and past a tooltip root, Tab's one lap within a root, the
//! fallback when the focused node unmounts, a handler's
//! [`EventCx::focus`], and the cause each `FocusGained` names.

use super::dispatch_tests::{As, HANDLES, PLAIN, Pad, TAKES, Win, down, mv, stamp, up};
use super::*;
use crate::input::{
    EditDirection, EditUnit, Input, Key, Modifiers, NamedKey, Point, Text, TextCommand, TextInput,
    Utf16Range, WheelPhase,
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
    w.phases.allow_text_dropped();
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
    })]);
    assert_eq!(
        moved(&mut w),
        ["a gained Program visible @0 0"],
        "a composition"
    );
}

/// `input` from the host's text system.
fn text(input: TextInput) -> Input {
    Input::Text {
        input,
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
        text(TextInput::Insert { text: insert }),
        text(TextInput::Mark {
            text: marked,
            selected,
        }),
        text(TextInput::Unmark),
        text(TextInput::Command(TextCommand::SelectAll)),
    ]);
    assert_eq!(
        log,
        [
            "field text Insert(\"é\") @110 120".to_owned(),
            format!("field text Mark {{ text: \"かな\", selected: {selected:?} }} @110 120"),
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
/// dropped and counted: nothing hears it.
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
    w.phases.allow_text_dropped();
    let insert = w.pending.text("a");
    assert!(
        w.send(&[text(TextInput::Insert { text: insert })])
            .is_empty()
    );
    assert_eq!(w.phases.text_dropped(), 3);
}

/// Until the input barrier turns it into the key it was, a debug build
/// stops at a dropped insert, which loses typed text.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "text typed at a focus that takes no text")]
fn a_debug_build_stops_at_a_dropped_insert() {
    let mut w = Win::new();
    text_field(&mut w, field().flags);
    let insert = w.pending.text("a");
    w.send(&[text(TextInput::Insert { text: insert })]);
}

/// The host hears whether the focus takes text when it changes: a focus
/// move, a flag change on the focused node, and an unmount (before the
/// fallback moves the focus) each show once.
#[test]
fn the_text_focus_is_taken_when_it_changes() {
    let mut w = Win::new();
    assert_eq!(w.phases.take_text_focus(), None, "no focus takes no text");
    let flags = field().flags | NodeFlags::TEXT_INPUT;
    let field = text_field(&mut w, flags);
    assert_eq!(w.phases.take_text_focus(), Some(true));
    assert_eq!(w.phases.take_text_focus(), None, "taken once");
    w.phases.lease().set_flags(field, field_flags()).unwrap();
    assert_eq!(w.phases.take_text_focus(), Some(false), "the flag cleared");
    w.phases.lease().set_flags(field, flags).unwrap();
    assert_eq!(w.phases.take_text_focus(), Some(true), "the flag set");
    w.phases.lease().unmount(field).unwrap();
    assert_eq!(w.phases.take_text_focus(), Some(false), "unmounted");
    w.frame();
    w.send(&[mv(5.0, 5.0)]);
    assert_eq!(w.phases.focused(), None, "the fallback found no field");
    assert_eq!(w.phases.take_text_focus(), None);
}

fn field_flags() -> NodeFlags {
    field().flags
}
