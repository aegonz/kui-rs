//! Gestures: a click and its count, the drag's slop, the long press (armed
//! only under `GESTURES`, fired once at its deadline, in order among the
//! input) and what disarms it, a long press's focus, the cancel that
//! reaches the long press's and the drag's handlers, and the wheel latch.

use std::time::{Duration, Instant};

use super::dispatch_tests::{As, CAPTURES, HANDLES, PLAIN, Pad, TAKES, Win, down, mv, stamp, up};
use super::*;
use crate::input::{Button, Input, Modifiers, Point, Stamp, WheelPhase};

fn ms(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn press(button: Button, pressed: bool, x: f32, y: f32, at: Instant) -> Input {
    let (at, modifiers, stamp) = (Point::new(x, y), Modifiers::NONE, Stamp::at(at));
    if pressed {
        Input::Down {
            button,
            at,
            modifiers,
            stamp,
        }
    } else {
        Input::Up {
            button,
            at,
            modifiers,
            stamp,
        }
    }
}

fn move_at(x: f32, y: f32, at: Instant) -> Input {
    Input::Move {
        at: Point::new(x, y),
        stamp: Stamp::at(at),
    }
}

/// `inputs`, dispatched at `now`.
fn send_at(w: &mut Win, now: Instant, inputs: &[Input]) -> Vec<String> {
    w.now = now;
    w.send(inputs)
}

/// The click lines of a press with `button` at (`x`, `y`) that went down
/// at `from` and up at `to` (ms from `base`).
fn clicks(
    w: &mut Win,
    base: Instant,
    button: Button,
    x: f32,
    y: f32,
    from: u64,
    to: u64,
) -> Vec<String> {
    let log = send_at(
        w,
        ms(base, to),
        &[
            press(button, true, x, y, ms(base, from)),
            press(button, false, x, y, ms(base, to)),
        ],
    );
    Win::only(&log, "click")
}

/// A press and its up on one node is a click, after the up and at the up's
/// position, to the target first and up its `POINTER` ancestors; an up on
/// another node, even within the slop, is none.
#[test]
fn a_press_and_its_up_on_one_node_is_a_click() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(root, "card", [0.0, 0.0, 500.0, 500.0], TAKES);
    let button = w.add(card, "button", [100.0, 100.0, 100.0, 50.0], HANDLES);
    w.add(button, "label", [5.0, 5.0, 20.0, 20.0], TAKES);
    w.add(card, "next", [200.0, 100.0, 100.0, 50.0], HANDLES);
    w.frame();
    assert_eq!(
        w.send(&[down(106.0, 106.0), up(107.0, 107.0)]),
        [
            "card enter",
            "button enter",
            "label enter",
            "label down 1 1",
            "button down 6 6",
            "label up 2 2",
            "button up 7 7",
            "label click 2 2 x1",
            "button click 7 7 x1"
        ]
    );
    let log = w.send(&[down(198.0, 110.0), up(201.0, 110.0)]);
    assert_eq!(Win::only(&log, "up"), ["next up 1 10"]);
    assert!(Win::only(&log, "click").is_empty(), "{log:?}");
}

/// A click counts one more than the last when it went down within 500 ms
/// of that click's up, within 4 points of its down, on the same node with
/// the same button; otherwise it counts 1.
#[test]
fn a_click_within_500_ms_of_the_last_counts_on() {
    let mut w = Win::new();
    let base = w.now;
    let root = w.root();
    w.add(root, "a", [0.0, 0.0, 100.0, 100.0], HANDLES);
    w.add(root, "b", [100.0, 0.0, 100.0, 100.0], HANDLES);
    w.frame();
    let primary = Button::Primary;
    let mut counts = Vec::new();
    for (x, from, to) in [
        (10.0, 0, 50),
        (12.0, 400, 450),
        (10.0, 950, 1000),
        (10.0, 1501, 1550),
    ] {
        counts.extend(clicks(&mut w, base, primary, x, 10.0, from, to));
    }
    assert_eq!(
        counts,
        [
            "a click 10 10 x1",
            "a click 12 10 x2",
            "a click 10 10 x3",
            "a click 10 10 x1"
        ],
        "a gap of 500 ms counts on, 501 does not"
    );
    let far = clicks(&mut w, base, primary, 15.0, 10.0, 1600, 1650);
    let other = clicks(&mut w, base, Button::Secondary, 15.0, 10.0, 1700, 1750);
    let next = clicks(&mut w, base, Button::Secondary, 110.0, 10.0, 1800, 1850);
    clicks(&mut w, base, Button::Secondary, 500.0, 10.0, 1900, 1950);
    let after = clicks(&mut w, base, Button::Secondary, 110.0, 10.0, 2000, 2050);
    assert_eq!(
        [far, other, next, after].concat(),
        [
            "a click 15 10 x1",
            "a click 15 10 x1",
            "b click 10 10 x1",
            "b click 10 10 x1"
        ],
        "5 points away, another button, another node, a press on nothing between"
    );
}

/// A move past the slop (more than 4 points from the down) starts a drag,
/// once, before the move that crossed, and no click follows; the drag's
/// handler may capture.
#[test]
fn a_move_past_the_slop_starts_a_drag_and_ends_the_click() {
    let mut w = Win::new();
    let root = w.root();
    let button = w.add(root, "button", [100.0, 100.0, 100.0, 50.0], HANDLES);
    w.frame();
    w.send(&[down(110.0, 110.0)]);
    let near = w.send(&[mv(113.0, 110.0), mv(110.0, 114.0)]);
    assert_eq!(near, ["button move 10 14"], "4 points is within the slop");
    assert_eq!(
        w.send(&[mv(113.0, 113.0)]),
        ["button drag 10 10 to 13 13", "button move 13 13"]
    );
    assert_eq!(
        w.send(&[mv(150.0, 120.0), up(150.0, 120.0)]),
        ["button move 50 20", "button up 50 20"],
        "one drag, and no click"
    );
    w.phases.lease().body_mut::<Pad>(button).unwrap().drags = true;
    w.send(&[down(110.0, 110.0)]);
    // Each move in its own dispatch: moves coalesce between barriers.
    let crossed = w.send(&[mv(120.0, 110.0)]);
    let log = [crossed, w.send(&[mv(600.0, 600.0), up(600.0, 600.0)])].concat();
    assert_eq!(
        log,
        [
            "button drag 10 10 to 20 10",
            "button move 20 10",
            "button move 500 500",
            "button up 500 500",
            "button leave"
        ],
        "captured at the drag's start"
    );
}

/// A press held 500 ms under a `GESTURES` node is a long press: its
/// deadline is asked for, it fires once at the first dispatch that
/// reaches it, up the target's `POINTER` ancestors, and no click follows.
/// Control: with no `GESTURES` node on the chain a held press arms
/// nothing, and its up is a click.
#[test]
fn a_long_press_fires_once_at_its_deadline_only_under_gestures() {
    let mut w = Win::new();
    let base = w.now;
    let root = w.root();
    let gestures = As {
        flags: NodeFlags::POINTER | NodeFlags::GESTURES,
        ..PLAIN
    };
    let card = w.add(root, "card", [0.0, 0.0, 500.0, 500.0], gestures);
    w.add(card, "item", [100.0, 100.0, 100.0, 50.0], TAKES);
    w.frame();
    let primary = Button::Primary;
    send_at(&mut w, base, &[press(primary, true, 110.0, 110.0, base)]);
    assert_eq!(w.phases.next_deadline(), Some(ms(base, 500)));
    assert!(send_at(&mut w, ms(base, 499), &[]).is_empty(), "not yet");
    assert_eq!(
        send_at(&mut w, ms(base, 500), &[]),
        ["item long 10 10", "card long 110 110"]
    );
    assert_eq!(w.phases.next_deadline(), None);
    assert!(send_at(&mut w, ms(base, 600), &[]).is_empty(), "once");
    let log = send_at(
        &mut w,
        ms(base, 700),
        &[press(primary, false, 110.0, 110.0, ms(base, 700))],
    );
    assert_eq!(log, ["item up 10 10", "card up 110 110"], "no click");
    w.phases
        .lease()
        .set_flags(card, NodeFlags::POINTER)
        .unwrap();
    send_at(
        &mut w,
        ms(base, 1000),
        &[press(primary, true, 110.0, 110.0, ms(base, 1000))],
    );
    assert_eq!(w.phases.next_deadline(), None);
    assert!(send_at(&mut w, ms(base, 2000), &[]).is_empty());
    let log = send_at(
        &mut w,
        ms(base, 2000),
        &[press(primary, false, 110.0, 110.0, ms(base, 2000))],
    );
    assert_eq!(
        Win::only(&log, "click"),
        ["item click 10 10 x1", "card click 110 110 x1"]
    );
}

/// The long press fires in order among the input, by the OS's stamps: an
/// up stamped before the deadline disarms it although its frame comes
/// after; a move past the slop stamped after it comes after the long
/// press. A cancel and the target's unmount disarm it too.
#[test]
fn the_long_press_fires_in_order_among_the_input() {
    let mut w = Win::new();
    let base = w.now;
    let root = w.root();
    let gestures = As {
        flags: NodeFlags::POINTER | NodeFlags::GESTURES,
        ..PLAIN
    };
    let item = w.add(root, "item", [100.0, 100.0, 100.0, 50.0], gestures);
    w.frame();
    let primary = Button::Primary;
    let at = |t| press(primary, true, 110.0, 110.0, ms(base, t));
    // The down in a frame of its own, so the deadline is armed when the
    // up's frame comes.
    send_at(&mut w, base, &[at(0)]);
    let log = send_at(
        &mut w,
        ms(base, 510),
        &[press(primary, false, 110.0, 110.0, ms(base, 490))],
    );
    assert!(Win::only(&log, "long").is_empty(), "{log:?}");
    assert_eq!(Win::only(&log, "click"), ["item click 10 10 x1"]);
    let log = send_at(
        &mut w,
        ms(base, 1530),
        &[at(1000), move_at(120.0, 110.0, ms(base, 1520))],
    );
    assert_eq!(
        log,
        [
            "item down 10 10",
            "item long 10 10",
            "item drag 10 10 to 20 10",
            "item move 20 10"
        ]
    );
    w.send(&[up(120.0, 110.0)]);
    send_at(
        &mut w,
        ms(base, 2000),
        &[at(2000), Input::Cancel { stamp: stamp() }],
    );
    assert_eq!(w.phases.next_deadline(), None, "a cancel disarms it");
    send_at(
        &mut w,
        ms(base, 3000),
        &[
            press(primary, false, 110.0, 110.0, ms(base, 3000)),
            at(3000),
        ],
    );
    w.take();
    w.phases.lease().unmount(item).unwrap();
    // The hovered item hears its `Leave` (F-819), and no long press.
    assert_eq!(send_at(&mut w, ms(base, 3600), &[]), ["item leave"]);
    assert_eq!(w.phases.next_deadline(), None, "the unmount disarms it");
}

/// A cancel reaches the node that handled the drag's start as well as the
/// one that handled the press, once each; the gesture ends, so the moves
/// after it start no drag and the up is swallowed with no click.
#[test]
fn a_cancel_reaches_the_drag_handler_too() {
    for apart in [true, false] {
        let mut w = Win::new();
        let root = w.root();
        let list = w.add(root, "list", [0.0, 0.0, 500.0, 500.0], HANDLES);
        let row = w.add(list, "row", [0.0, 100.0, 500.0, 50.0], TAKES);
        if apart {
            w.phases.lease().body_mut::<Pad>(row).unwrap().only = "down";
        }
        w.frame();
        w.send(&[down(10.0, 110.0), mv(30.0, 110.0)]);
        let cancels = w.send(&[Input::Cancel { stamp: stamp() }]);
        let after = w.send(&[mv(30.0, 120.0), mv(90.0, 140.0), up(90.0, 140.0)]);
        if apart {
            assert_eq!(cancels, ["row cancel", "list cancel"]);
        } else {
            assert_eq!(cancels, ["list cancel"]);
        }
        for what in ["drag", "up", "click"] {
            assert!(Win::only(&after, what).is_empty(), "{what}: {after:?}");
        }
    }
}

/// A long press's handler takes the focus for its node, whether the long
/// press fires at its deadline with nothing waiting or before a later
/// input.
#[test]
fn a_long_press_handler_can_take_the_focus() {
    for later in [false, true] {
        let mut w = Win::new();
        let root = w.root();
        let flags = NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS;
        let list = As {
            flags: flags | NodeFlags::GESTURES,
            handles: true,
            ..PLAIN
        };
        let list = w.add(root, "list", [0.0, 0.0, 500.0, 500.0], list);
        let field = w.add(
            list,
            "field",
            [0.0, 100.0, 500.0, 50.0],
            As { flags, ..PLAIN },
        );
        w.phases.lease().body_mut::<Pad>(list).unwrap().focuses = true;
        w.frame();
        let base = Instant::now();
        send_at(
            &mut w,
            base,
            &[press(Button::Primary, true, 10.0, 110.0, base)],
        );
        assert_eq!(w.phases.focused(), Some(field), "the down's");
        let late = [move_at(10.0, 110.0, ms(base, 600))];
        send_at(&mut w, ms(base, 600), if later { &late } else { &[] });
        assert_eq!(w.phases.focused(), Some(list), "later: {later}");
    }
}

/// A captor another node takes the pointer from hears `Cancel` then, since
/// its up goes to the new captor: the key captures at its down and handles
/// the long press, the board takes the pointer at the drag's start, and
/// the key hears the cancel before the move goes to the board. A later
/// cancel of the press reaches the board alone. Control: a captor that
/// captures again hears none.
#[test]
fn a_captor_the_pointer_is_taken_from_hears_a_cancel() {
    let mut w = Win::new();
    let root = w.root();
    let flags = NodeFlags::POINTER | NodeFlags::GESTURES;
    let board = w.add(
        root,
        "board",
        [0.0, 0.0, 500.0, 500.0],
        As { flags, ..HANDLES },
    );
    let key = w.add(board, "key", [100.0, 100.0, 100.0, 100.0], CAPTURES);
    w.phases.lease().body_mut::<Pad>(board).unwrap().drags = true;
    w.phases.lease().body_mut::<Pad>(key).unwrap().passes = "drag";
    w.frame();
    let base = Instant::now();
    let primary = Button::Primary;
    send_at(&mut w, base, &[press(primary, true, 150.0, 150.0, base)]);
    assert_eq!(w.phases.captor(), Some(key));
    assert_eq!(send_at(&mut w, ms(base, 600), &[]), ["key long 50 50"]);
    let log = send_at(
        &mut w,
        ms(base, 700),
        &[move_at(180.0, 150.0, ms(base, 700))],
    );
    assert_eq!(
        log,
        [
            "key drag 50 50 to 80 50",
            "board drag 150 150 to 180 150",
            "key cancel",
            "board move 180 150"
        ]
    );
    assert_eq!(w.phases.captor(), Some(board));
    let cancel = [Input::Cancel { stamp: stamp() }];
    assert_eq!(send_at(&mut w, ms(base, 800), &cancel), ["board cancel"]);
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(key).unwrap();
        (pad.passes, pad.drags) = ("", true);
    }
    let up = press(primary, false, 180.0, 150.0, ms(base, 900));
    let down = press(primary, true, 150.0, 150.0, ms(base, 1000));
    send_at(&mut w, ms(base, 1000), &[up, down]);
    let log = send_at(
        &mut w,
        ms(base, 1100),
        &[move_at(180.0, 150.0, ms(base, 1100))],
    );
    assert_eq!(log, ["key drag 50 50 to 80 50", "key move 80 50"]);
    assert_eq!(w.phases.captor(), Some(key));
}

/// A captor the pointer is taken from at a long press hears nothing more
/// of the press: the drag that follows starts at the new captor, and a
/// later cancel reaches the new captor alone.
#[test]
fn a_drag_after_the_pointer_was_taken_starts_at_the_new_captor() {
    let mut w = Win::new();
    let root = w.root();
    let flags = NodeFlags::POINTER | NodeFlags::GESTURES;
    let board = w.add(
        root,
        "board",
        [0.0, 0.0, 500.0, 500.0],
        As { flags, ..HANDLES },
    );
    let key = w.add(board, "key", [100.0, 100.0, 100.0, 100.0], CAPTURES);
    w.phases.lease().body_mut::<Pad>(board).unwrap().captures_on = "long";
    w.phases.lease().body_mut::<Pad>(key).unwrap().passes = "long";
    w.frame();
    let base = Instant::now();
    send_at(
        &mut w,
        base,
        &[press(Button::Primary, true, 150.0, 150.0, base)],
    );
    let log = send_at(&mut w, ms(base, 600), &[]);
    assert_eq!(log, ["key long 50 50", "board long 150 150", "key cancel"]);
    assert_eq!(w.phases.captor(), Some(board));
    let log = send_at(
        &mut w,
        ms(base, 700),
        &[move_at(180.0, 150.0, ms(base, 700))],
    );
    assert_eq!(log, ["board drag 150 150 to 180 150", "board move 180 150"]);
    let cancel = [Input::Cancel { stamp: stamp() }];
    assert_eq!(send_at(&mut w, ms(base, 800), &cancel), ["board cancel"]);
}

/// A new captor that the old captor's cancel unmounts holds nothing: the
/// press is over, at a drag's start or a long press, and the rest of it is
/// swallowed, so the node behind hears no up.
#[test]
fn a_captor_the_old_captors_cancel_unmounts_holds_nothing() {
    for long in [false, true] {
        let mut w = Win::new();
        let root = w.root();
        let flags = NodeFlags::POINTER | NodeFlags::GESTURES;
        w.add(root, "back", [0.0, 0.0, 500.0, 500.0], HANDLES);
        let board = w.add(
            root,
            "board",
            [0.0, 0.0, 500.0, 500.0],
            As { flags, ..HANDLES },
        );
        let key = w.add(board, "key", [100.0, 100.0, 100.0, 100.0], CAPTURES);
        {
            let mut lease = w.phases.lease();
            let pad = lease.body_mut::<Pad>(board).unwrap();
            (pad.drags, pad.captures_on) = (!long, if long { "long" } else { "" });
            let pad = lease.body_mut::<Pad>(key).unwrap();
            pad.passes = if long { "long" } else { "drag" };
            pad.unmounts_on = ("cancel", Some(board));
        }
        w.frame();
        let base = Instant::now();
        let primary = Button::Primary;
        send_at(&mut w, base, &[press(primary, true, 150.0, 150.0, base)]);
        let log = if long {
            send_at(
                &mut w,
                ms(base, 600),
                &[press(primary, false, 150.0, 150.0, ms(base, 600))],
            )
        } else {
            let log = send_at(
                &mut w,
                ms(base, 100),
                &[move_at(180.0, 150.0, ms(base, 100))],
            );
            let up = press(primary, false, 180.0, 150.0, ms(base, 200));
            [log, send_at(&mut w, ms(base, 200), &[up])].concat()
        };
        let taken = if long {
            ["key long 50 50", "board long 150 150", "key cancel"]
        } else {
            [
                "key drag 50 50 to 80 50",
                "board drag 150 150 to 180 150",
                "key cancel",
            ]
        };
        // The capture ends, so the chain follows the pointer to the node
        // behind: the unmounted key and board hear their `Leave` first,
        // deepest first (F-819), the drag's move goes to the node behind as
        // a hover, and the up is swallowed.
        let after: &[&str] = if long {
            &["key leave", "board leave", "back enter"]
        } else {
            &[
                "key leave",
                "board leave",
                "back enter",
                "back move 180 150",
            ]
        };
        assert_eq!(log, [&taken[..], after].concat(), "long: {long}");
        assert_eq!(w.phases.captor(), None);
    }
}

/// Once another node takes the pointer, the press is the new captor's: the
/// old captor unmounting itself at its cancel cancels nothing, and the new
/// captor hears the moves and the up.
#[test]
fn the_old_captors_unmount_leaves_the_new_captors_press() {
    let mut w = Win::new();
    let root = w.root();
    let flags = NodeFlags::POINTER | NodeFlags::GESTURES;
    let board = w.add(
        root,
        "board",
        [0.0, 0.0, 500.0, 500.0],
        As { flags, ..HANDLES },
    );
    let key = w.add(board, "key", [100.0, 100.0, 100.0, 100.0], CAPTURES);
    w.phases.lease().body_mut::<Pad>(board).unwrap().drags = true;
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(key).unwrap();
        (pad.passes, pad.unmounts_on) = ("drag", ("cancel", Some(key)));
    }
    w.frame();
    let base = Instant::now();
    let primary = Button::Primary;
    send_at(&mut w, base, &[press(primary, true, 150.0, 150.0, base)]);
    let log = send_at(
        &mut w,
        ms(base, 100),
        &[move_at(180.0, 150.0, ms(base, 100))],
    );
    assert_eq!(
        log,
        [
            "key drag 50 50 to 80 50",
            "board drag 150 150 to 180 150",
            "key cancel",
            "board move 180 150",
            // The key was hovered: it hears its `Leave` after the input
            // whose handler unmounted it (F-819).
            "key leave"
        ]
    );
    let rest = [
        move_at(200.0, 150.0, ms(base, 200)),
        press(primary, false, 200.0, 150.0, ms(base, 300)),
    ];
    let log = send_at(&mut w, ms(base, 300), &rest);
    assert_eq!(log, ["board move 200 150", "board up 200 150"]);
    assert_eq!(w.phases.captor(), None);
}

/// A cancel reaches the long press's handler and the drag's, each once,
/// when they are different nodes.
#[test]
fn a_cancel_reaches_the_long_press_and_drag_handlers() {
    let mut w = Win::new();
    let root = w.root();
    let flags = NodeFlags::POINTER | NodeFlags::GESTURES;
    let list = w.add(
        root,
        "list",
        [0.0, 0.0, 500.0, 500.0],
        As { flags, ..PLAIN },
    );
    let row = w.add(list, "row", [0.0, 100.0, 500.0, 50.0], TAKES);
    w.phases.lease().body_mut::<Pad>(list).unwrap().only = "long";
    w.phases.lease().body_mut::<Pad>(row).unwrap().only = "drag";
    w.frame();
    let base = Instant::now();
    send_at(
        &mut w,
        base,
        &[press(Button::Primary, true, 10.0, 110.0, base)],
    );
    send_at(
        &mut w,
        ms(base, 600),
        &[move_at(30.0, 110.0, ms(base, 600))],
    );
    let cancel = [Input::Cancel { stamp: stamp() }];
    assert_eq!(
        send_at(&mut w, ms(base, 700), &cancel),
        ["list cancel", "row cancel"]
    );
}

fn scroll(dy: f32, phase: WheelPhase) -> Input {
    Input::Wheel {
        delta: Point::new(0.0, dy),
        phase,
        stamp: stamp(),
    }
}

/// A phased scroll keeps to the node that took its first move (here the
/// node it began over, which takes every wheel), through its momentum,
/// with no hit test, though the pointer comes over an inner scroller; a
/// wheel click is hit-tested, and the next sequence begins afresh.
#[test]
fn a_phased_scroll_keeps_to_the_node_that_took_its_first_move() {
    let mut w = Win::new();
    let root = w.root();
    let outer = w.add(root, "outer", [0.0, 0.0, 500.0, 500.0], HANDLES);
    w.add(outer, "inner", [100.0, 100.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Began)]),
        ["outer wheel 0 at 10 10 Began"]
    );
    let tests = w.phases.visits().hit_tests();
    let phases = [
        WheelPhase::Changed,
        WheelPhase::Ended,
        WheelPhase::MomentumBegan,
        WheelPhase::Momentum,
        WheelPhase::MomentumEnded,
    ];
    let mut log = Vec::new();
    for phase in phases {
        w.take();
        w.send(&[mv(150.0, 150.0)]);
        w.take();
        log.extend(w.send(&[scroll(1.0, phase)]));
    }
    assert_eq!(
        log,
        [
            "outer wheel 1 at 150 150 Changed",
            "outer wheel 1 at 150 150 Ended",
            "outer wheel 1 at 150 150 MomentumBegan",
            "outer wheel 1 at 150 150 Momentum",
            "outer wheel 1 at 150 150 MomentumEnded"
        ]
    );
    assert_eq!(
        w.phases.visits().hit_tests(),
        tests + 5,
        "the moves' hit tests alone"
    );
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Began)]),
        ["inner wheel 0 at 50 50 Began"],
        "the next sequence"
    );
    assert_eq!(
        w.send(&[mv(10.0, 10.0), scroll(2.0, WheelPhase::None)]),
        ["inner leave", "outer move 10 10", "outer wheel 2 at 10 10"],
        "a wheel click is hit-tested"
    );
}

/// The OS taking the pointer sends the latched node a `Cancelled` wheel
/// and drops the rest of its sequence; so does the unmount of the node
/// that keeps it, with no event but the `Leave` it hears as a hovered node
/// that unmounted (F-819). The next sequence begins afresh.
#[test]
fn a_cancel_or_an_unmount_ends_the_latch() {
    let mut w = Win::new();
    let root = w.root();
    let outer = w.add(root, "outer", [0.0, 0.0, 500.0, 500.0], HANDLES);
    let inner = w.add(outer, "inner", [100.0, 100.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[mv(150.0, 150.0), scroll(0.0, WheelPhase::Began)]);
    w.take();
    assert_eq!(
        w.send(&[Input::Cancel { stamp: stamp() }]),
        ["inner wheel 0 at 50 50 Cancelled"]
    );
    for phase in [WheelPhase::Changed, WheelPhase::Ended, WheelPhase::Momentum] {
        assert!(w.send(&[scroll(1.0, phase)]).is_empty(), "{phase:?}");
    }
    w.send(&[scroll(0.0, WheelPhase::MomentumEnded)]);
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["inner wheel 1 at 50 50 Began"]
    );
    w.phases.lease().unmount(inner).unwrap();
    assert_eq!(w.send(&[scroll(1.0, WheelPhase::Changed)]), ["inner leave"]);
    assert!(w.send(&[scroll(1.0, WheelPhase::Cancelled)]).is_empty());
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Began)]),
        ["outer wheel 0 at 150 150 Began"]
    );
}

/// A latched sequence goes on to its node after the pointer leaves the
/// window, at the pointer's last place; one begun over nothing takes no
/// node that slides under the pointer, until it ends.
#[test]
fn a_latch_outlives_a_leave_and_a_scroll_begun_over_nothing_drops() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "inner", [100.0, 100.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[mv(150.0, 150.0), scroll(0.0, WheelPhase::Began)]);
    w.send(&[Input::Leave { stamp: stamp() }]);
    assert_eq!(
        w.send(&[
            scroll(1.0, WheelPhase::Momentum),
            scroll(0.0, WheelPhase::MomentumEnded)
        ]),
        [
            "inner wheel 1 at 50 50 Momentum",
            "inner wheel 0 at 50 50 MomentumEnded"
        ]
    );
    w.send(&[mv(700.0, 700.0), scroll(0.0, WheelPhase::Began)]);
    w.send(&[mv(150.0, 150.0)]);
    assert!(w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty());
    assert!(w.send(&[scroll(0.0, WheelPhase::Ended)]).is_empty());
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Began)]),
        ["inner wheel 0 at 50 50 Began"]
    );
}

/// An end with no latch goes nowhere: no node holds its sequence. With no
/// wheel yet, or after a sequence that began while the pointer was out of
/// the window, a cancel or an end with the pointer since come over a node
/// is not hit-tested to it (as kui-app's cancel of a sequence kui-core
/// never latched must not be). Control: a latched sequence's cancel
/// reaches its node.
#[test]
fn an_end_with_no_latch_goes_nowhere() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "inner", [100.0, 100.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[mv(150.0, 150.0)]);
    let ends = [WheelPhase::Cancelled, WheelPhase::MomentumEnded];
    for end in ends {
        assert!(
            w.send(&[scroll(0.0, end)]).is_empty(),
            "{end:?}, no wheel yet"
        );
    }
    w.send(&[Input::Leave { stamp: stamp() }]);
    assert!(w.send(&[scroll(0.0, WheelPhase::Began)]).is_empty());
    w.send(&[mv(150.0, 150.0)]);
    for end in ends {
        assert!(
            w.send(&[scroll(0.0, end)]).is_empty(),
            "{end:?}, begun outside"
        );
    }
    w.send(&[scroll(0.0, WheelPhase::Began)]);
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Cancelled)]),
        ["inner wheel 0 at 50 50 Cancelled"]
    );
}

/// Momentum that opens a sequence of its own over nothing goes nowhere, as
/// a sequence the fingers begin over nothing does: a node that comes under
/// the pointer takes none of its updates, and the next sequence begins
/// afresh.
#[test]
fn momentum_begun_over_nothing_goes_nowhere() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "inner", [100.0, 100.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[mv(700.0, 700.0)]);
    assert!(w.send(&[scroll(1.0, WheelPhase::MomentumBegan)]).is_empty());
    w.send(&[mv(150.0, 150.0)]);
    let rest = [
        scroll(1.0, WheelPhase::Momentum),
        scroll(0.0, WheelPhase::MomentumEnded),
    ];
    assert!(w.send(&rest).is_empty());
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::MomentumBegan)]),
        ["inner wheel 1 at 50 50 MomentumBegan"],
        "the next sequence"
    );
}

/// A list, a grip that captures on a down, and a pane, side by side; and
/// the list and the grip.
fn list_grip_pane_ids() -> (Win, NodeId, NodeId) {
    let mut w = Win::new();
    let root = w.root();
    let list = w.add(root, "list", [0.0, 0.0, 100.0, 100.0], HANDLES);
    let grip = w.add(root, "grip", [300.0, 0.0, 100.0, 100.0], CAPTURES);
    w.add(root, "pane", [600.0, 0.0, 100.0, 100.0], HANDLES);
    w.frame();
    (w, list, grip)
}

/// [`list_grip_pane_ids`], with the grip only.
fn list_grip_pane() -> (Win, NodeId) {
    let (w, _, grip) = list_grip_pane_ids();
    (w, grip)
}

/// A capture that begins during another node's scroll ends that scroll:
/// the list, latched by a sequence its momentum still runs, hears
/// `Cancelled` when the grip captures, and the sequence's end reaches no
/// node, the grip included. After the capture, momentum that opens a
/// sequence of its own is hit-tested, so it reaches the pane under the
/// pointer, not the list.
#[test]
fn a_capture_ends_the_scroll_it_interrupts() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(50.0, 50.0)]);
    for phase in [WheelPhase::Began, WheelPhase::Ended] {
        w.send(&[scroll(1.0, phase)]);
    }
    w.send(&[scroll(1.0, WheelPhase::MomentumBegan)]);
    let log = w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["list wheel 0 at 350 50 Cancelled"]
    );
    assert!(
        w.send(&[scroll(0.0, WheelPhase::MomentumEnded)]).is_empty(),
        "the end of the sequence the capture ended"
    );
    w.send(&[up(350.0, 50.0), mv(650.0, 50.0)]);
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::MomentumBegan)]),
        ["pane wheel 1 at 50 50 MomentumBegan"]
    );
}

/// A captor holds the sequence it began: the capture ends the last
/// sequence (lifted over the list with no momentum) for the list; the
/// cancel that ends it for the host then reaches no node, and the next
/// sequence's start goes to the grip. After the capture the rest of that
/// sequence, its end too, stays on the grip though the pointer is over
/// the pane.
#[test]
fn a_captor_holds_the_sequence_it_began() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(50.0, 50.0)]);
    for phase in [WheelPhase::Began, WheelPhase::Changed, WheelPhase::Ended] {
        w.send(&[scroll(1.0, phase)]);
    }
    let log = w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["list wheel 0 at 350 50 Cancelled"]
    );
    assert_eq!(
        w.send(&[
            scroll(0.0, WheelPhase::Cancelled),
            scroll(0.0, WheelPhase::Began)
        ]),
        ["grip wheel 0 at 50 50 Began"]
    );
    w.send(&[up(350.0, 50.0), mv(650.0, 50.0)]);
    assert_eq!(
        w.send(&[
            scroll(1.0, WheelPhase::Changed),
            scroll(0.0, WheelPhase::Ended),
            scroll(0.0, WheelPhase::Cancelled)
        ]),
        [
            "grip wheel 1 at 350 50 Changed",
            "grip wheel 0 at 350 50 Ended",
            "grip wheel 0 at 350 50 Cancelled"
        ]
    );
}

/// The rest of a sequence the capture ended reaches no node: not the
/// grip during the capture, though a wheel click still does, and not the
/// list after it. Its end opens the latch: momentum that opens a sequence
/// of its own then reaches the pane under the pointer.
#[test]
fn a_sequence_the_capture_ended_reaches_no_node() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(50.0, 50.0), scroll(1.0, WheelPhase::Began)]);
    w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    w.take();
    assert!(
        w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty(),
        "during the capture"
    );
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::None)]),
        ["grip wheel 1 at 50 50"],
        "a wheel click, during the capture"
    );
    w.send(&[up(350.0, 50.0), mv(50.0, 50.0)]);
    w.take();
    assert!(
        w.send(&[
            scroll(1.0, WheelPhase::Changed),
            scroll(1.0, WheelPhase::Ended),
            scroll(1.0, WheelPhase::MomentumBegan),
            scroll(0.0, WheelPhase::MomentumEnded)
        ])
        .is_empty(),
        "after it, over the list"
    );
    w.send(&[mv(650.0, 50.0)]);
    w.take();
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::MomentumBegan)]),
        ["pane wheel 1 at 50 50 MomentumBegan"]
    );
}

/// A capture ends the captor's own scroll too: a sequence begun over the
/// grip, then a down on the grip, hears `Cancelled`, and its rest goes
/// nowhere.
#[test]
fn a_capture_ends_even_the_captors_own_scroll() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(350.0, 50.0), scroll(1.0, WheelPhase::Began)]);
    let log = w.send(&[down(350.0, 50.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["grip wheel 0 at 50 50 Cancelled"]
    );
    assert!(w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty());
}

/// A capture by a row ends the scroll its list took: the list took the
/// first moving wheel from the row the pointer was over, so it keeps the
/// sequence, and the row's capture sends `Cancelled` to it alone.
#[test]
fn a_capture_by_a_row_ends_the_scroll_its_list_took() {
    let mut w = Win::new();
    let root = w.root();
    let list = w.add(root, "list", [0.0, 0.0, 200.0, 200.0], HANDLES);
    let grabs = As {
        captures: true,
        ..TAKES
    };
    w.add(list, "row", [0.0, 0.0, 200.0, 50.0], grabs);
    w.frame();
    w.send(&[mv(50.0, 25.0)]);
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["row wheel 1 at 50 25 Began", "list wheel 1 at 50 25 Began"]
    );
    let log = w.send(&[down(50.0, 25.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["list wheel 0 at 50 25 Cancelled"]
    );
    assert!(w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty());
}

/// A captor that captures again, at its drag's start, begins nothing: the
/// sequence it began under its capture keeps to it.
#[test]
fn a_captor_that_captures_again_keeps_its_sequence() {
    let (mut w, grip) = list_grip_pane();
    w.phases.lease().body_mut::<Pad>(grip).unwrap().drags = true;
    w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    w.take();
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["grip wheel 1 at 50 50 Began"]
    );
    assert_eq!(
        w.send(&[mv(380.0, 50.0)]),
        ["grip drag 50 50 to 80 50", "grip move 80 50"]
    );
    assert_eq!(w.phases.captor(), Some(grip));
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Changed)]),
        ["grip wheel 1 at 80 50 Changed"]
    );
}

/// A capture handed from one node to another ends the scroll the first
/// took under its capture: the board captures at the card's down and
/// begins a scroll, the card takes the pointer at its drag's start, and
/// the board hears `Cancelled`; the rest of the sequence reaches neither.
#[test]
fn a_capture_handed_on_ends_the_first_captors_scroll() {
    let mut w = Win::new();
    let root = w.root();
    let board = w.add(root, "board", [0.0, 0.0, 500.0, 500.0], CAPTURES);
    let card = w.add(board, "card", [100.0, 100.0, 100.0, 100.0], TAKES);
    w.frame();
    w.phases.lease().body_mut::<Pad>(card).unwrap().drags = true;
    w.phases.lease().body_mut::<Pad>(card).unwrap().only = "drag";
    w.send(&[mv(150.0, 150.0), down(150.0, 150.0)]);
    assert_eq!(w.phases.captor(), Some(board));
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["board wheel 1 at 150 150 Began"]
    );
    let log = w.send(&[mv(180.0, 150.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["board wheel 0 at 180 150 Cancelled"]
    );
    assert_eq!(w.phases.captor(), Some(card));
    assert!(w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty());
}

/// A capture at a drag's start ends the scroll in progress, as one at a
/// down does: the pane, pressed with no capture, takes the pointer when
/// the drag starts, and the list hears `Cancelled`.
#[test]
fn a_capture_at_a_drags_start_ends_the_scroll() {
    let (mut w, _) = list_grip_pane();
    let pane = w.phases.hit(Point::new(650.0, 50.0)).unwrap();
    w.phases.lease().body_mut::<Pad>(pane).unwrap().drags = true;
    w.send(&[mv(50.0, 50.0), scroll(1.0, WheelPhase::Began)]);
    let log = w.send(&[mv(650.0, 50.0), down(650.0, 50.0)]);
    assert!(Win::only(&log, "wheel").is_empty(), "{log:?}");
    let log = w.send(&[mv(680.0, 50.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["list wheel 0 at 680 50 Cancelled"]
    );
    assert_eq!(w.phases.captor(), Some(pane));
    assert!(w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty());
}

/// A capture after the latched node unmounted ends its sequence with no
/// event: the rest reaches neither node, the captor included. Control: the
/// next sequence reaches the grip.
#[test]
fn a_capture_after_the_scrollers_unmount_ends_its_sequence() {
    let (mut w, list, _) = list_grip_pane_ids();
    w.send(&[mv(50.0, 50.0), scroll(1.0, WheelPhase::Began)]);
    w.phases.lease().unmount(list).unwrap();
    let log = w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    assert!(Win::only(&log, "wheel").is_empty(), "{log:?}");
    for phase in [WheelPhase::Changed, WheelPhase::MomentumEnded] {
        assert!(w.send(&[scroll(1.0, phase)]).is_empty(), "{phase:?}");
    }
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["grip wheel 1 at 50 50 Began"]
    );
}

/// A node that the cancel's handler unmounts takes no capture: the list,
/// hearing `Cancelled` when the grip captures, unmounts the grip.
#[test]
fn a_node_the_cancel_unmounts_takes_no_capture() {
    let (mut w, list, grip) = list_grip_pane_ids();
    w.send(&[mv(50.0, 50.0), scroll(1.0, WheelPhase::Began)]);
    w.phases.lease().body_mut::<Pad>(list).unwrap().unmounts_on =
        ("wheel 0 at 350 50 Cancelled", Some(grip));
    let log = w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["list wheel 0 at 350 50 Cancelled"]
    );
    assert_eq!(w.phases.captor(), None);
}

/// A captor that lets go in the wheel of its own sequence keeps that
/// sequence: the rest goes to it by the latch, though the pointer is over
/// the pane. So does one that lets go in the first move of a sequence it
/// began with a still wheel.
#[test]
fn a_captor_letting_go_in_its_own_wheel_keeps_its_sequence() {
    for began in [1.0, 0.0] {
        let (mut w, grip) = list_grip_pane();
        w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
        w.send(&[scroll(began, WheelPhase::Began)]);
        w.phases.lease().body_mut::<Pad>(grip).unwrap().releases_on = "wheel";
        w.take();
        assert_eq!(
            w.send(&[scroll(1.0, WheelPhase::Changed)]),
            ["grip wheel 1 at 50 50 Changed"]
        );
        assert_eq!(w.phases.captor(), None, "the grip let go: {began}");
        w.send(&[mv(650.0, 50.0)]);
        w.take();
        assert_eq!(
            w.send(&[scroll(1.0, WheelPhase::Changed)]),
            ["grip wheel 1 at 350 50 Changed"],
            "{began}"
        );
    }
}

/// An end with no latch reaches no captor either: no node holds its
/// sequence. Control: the end of a sequence the grip began under its
/// capture reaches it.
#[test]
fn an_end_with_no_latch_reaches_no_captor() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    w.take();
    for end in [WheelPhase::Cancelled, WheelPhase::MomentumEnded] {
        assert!(w.send(&[scroll(0.0, end)]).is_empty(), "{end:?}");
    }
    w.send(&[scroll(0.0, WheelPhase::Began)]);
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Cancelled)]),
        ["grip wheel 0 at 50 50 Cancelled"]
    );
}

/// A captor holds a sequence no node held when it reached the captor:
/// momentum that opens its own sequence under the grip, and after the
/// capture its update and end stay on the grip, not the pane under the
/// pointer.
#[test]
fn a_captor_holds_momentum_that_opens_under_it() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    w.take();
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::MomentumBegan)]),
        ["grip wheel 1 at 50 50 MomentumBegan"]
    );
    w.send(&[up(350.0, 50.0), mv(650.0, 50.0)]);
    assert_eq!(
        w.send(&[
            scroll(1.0, WheelPhase::Momentum),
            scroll(0.0, WheelPhase::MomentumEnded)
        ]),
        [
            "grip wheel 1 at 350 50 Momentum",
            "grip wheel 0 at 350 50 MomentumEnded"
        ]
    );
}

/// A scroll view that scrolls down ([`NodeFlags::SCROLLS_Y`]); its
/// [`Pad::scrolls`] says the ways it can scroll now.
const DOWN_VIEW: As = As {
    flags: NodeFlags::from_bits(NodeFlags::POINTER.bits() | NodeFlags::SCROLLS_Y.bits()),
    ..TAKES
};
/// A scroll view that scrolls across ([`NodeFlags::SCROLLS_X`]).
const ACROSS_VIEW: As = As {
    flags: NodeFlags::from_bits(NodeFlags::POINTER.bits() | NodeFlags::SCROLLS_X.bits()),
    ..TAKES
};
/// Ways a scroller can scroll now: down only, across only, neither.
const DOWN: [bool; 2] = [false, true];
const ACROSS: [bool; 2] = [true, false];
const EDGE: [bool; 2] = [false, false];

fn swipe(dx: f32, dy: f32, phase: WheelPhase) -> Input {
    Input::Wheel {
        delta: Point::new(dx, dy),
        phase,
        stamp: stamp(),
    }
}

/// A trackpad gesture of `dx`, `dy` a wheel: a still `Began` (as a
/// trackpad's can be), two moves, the lift, and its momentum to the end.
fn gesture(dx: f32, dy: f32) -> [Input; 7] {
    [
        swipe(0.0, 0.0, WheelPhase::Began),
        swipe(dx, dy, WheelPhase::Changed),
        swipe(dx, dy, WheelPhase::Changed),
        swipe(0.0, 0.0, WheelPhase::Ended),
        swipe(dx, dy, WheelPhase::MomentumBegan),
        swipe(dx, dy, WheelPhase::Momentum),
        swipe(0.0, 0.0, WheelPhase::MomentumEnded),
    ]
}

/// `inputs`, one dispatch each, so that no two wheels merge.
fn send_each(w: &mut Win, inputs: &[Input]) -> Vec<String> {
    inputs.iter().flat_map(|&input| w.send(&[input])).collect()
}

/// The log lines of `gesture(dx, dy)`'s wheels from its second move on,
/// all to `name` at `x`, `y`.
fn rest_to(name: &str, dx: f32, dy: f32, x: f32, y: f32) -> Vec<String> {
    let delta = if dx == 0.0 {
        format!("{dy}")
    } else {
        format!("{dx},{dy}")
    };
    [
        (delta.as_str(), "Changed"),
        ("0", "Ended"),
        (delta.as_str(), "MomentumBegan"),
        (delta.as_str(), "Momentum"),
        ("0", "MomentumEnded"),
    ]
    .map(|(delta, phase)| format!("{name} wheel {delta} at {x} {y} {phase}"))
    .to_vec()
}

/// A page [0, 0, 500, 500] mounted `page`, that can scroll `now`, with
/// `name` mounted `how` at [100, 100, 100, 100] in it, which can scroll
/// `axes` when given, and the pointer over that node; and the page and the
/// node.
fn page_over(
    (page, now): (As, [bool; 2]),
    name: &'static str,
    how: As,
    axes: Option<[bool; 2]>,
) -> (Win, NodeId, NodeId) {
    let mut w = Win::new();
    let root = w.root();
    let outer = w.add(root, "page", [0.0, 0.0, 500.0, 500.0], page);
    let inner = w.add(outer, name, [100.0, 100.0, 100.0, 100.0], how);
    w.frame();
    w.phases.lease().body_mut::<Pad>(outer).unwrap().scrolls = Some(now);
    w.phases.lease().body_mut::<Pad>(inner).unwrap().scrolls = axes;
    w.send(&[mv(150.0, 150.0)]);
    (w, outer, inner)
}

/// A widget that does nothing with the wheel passes it on (F-289): a
/// gesture begun over a label goes up from it until its first moving
/// wheel, which the page takes, and the page alone hears the rest,
/// momentum included, and the OS's cancel of the next gesture. A cancel
/// before any wheel moved goes up from the label, as the still wheels do.
#[test]
fn a_widget_that_ignores_the_wheel_passes_it_on() {
    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "label", TAKES, None);
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    assert_eq!(
        w.send(&[began, first]),
        [
            "label wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "label wheel 1 at 50 50 Changed",
            "page wheel 1 at 150 150 Changed"
        ]
    );
    assert_eq!(w.send(&rest), rest_to("page", 0.0, 1.0, 150.0, 150.0));
    w.send(&[began, first]);
    let cancel = Input::Cancel { stamp: stamp() };
    assert_eq!(w.send(&[cancel]), ["page wheel 0 at 150 150 Cancelled"]);
    w.send(&[swipe(0.0, 0.0, WheelPhase::Cancelled), began]);
    assert_eq!(
        w.send(&[cancel]),
        [
            "label wheel 0 at 50 50 Cancelled",
            "page wheel 0 at 150 150 Cancelled"
        ],
        "before a wheel moved"
    );
}

/// An inner scroller at its edge when the first wheel moves passes the
/// sequence on: the page keeps it to its end, momentum included, though
/// the list can scroll that way again after the first wheel. Control: the
/// next gesture, with the list able to scroll, stays on the list.
#[test]
fn a_scroller_at_its_edge_at_the_first_move_passes_the_sequence_on() {
    let (mut w, _, list) = page_over((DOWN_VIEW, DOWN), "list", DOWN_VIEW, Some(EDGE));
    let [began, first, rest @ ..] = gesture(0.0, -1.0);
    assert_eq!(
        w.send(&[began, first]),
        [
            "list wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "list wheel -1 at 50 50 Changed",
            "page wheel -1 at 150 150 Changed"
        ]
    );
    w.phases.lease().body_mut::<Pad>(list).unwrap().scrolls = Some(DOWN);
    assert_eq!(w.send(&rest), rest_to("page", 0.0, -1.0, 150.0, 150.0));
    let log = send_each(&mut w, &gesture(0.0, 1.0));
    assert_eq!(
        Win::only(&log, "page"),
        ["page wheel 0 at 150 150 Began"],
        "{log:?}"
    );
}

/// A scroller that took the sequence keeps it at its edge, momentum
/// included: it passes the rest on, and the page under it hears none,
/// nor the OS's cancel of the next one.
#[test]
fn a_scroller_keeps_its_sequence_past_its_edge() {
    let (mut w, _, list) = page_over((DOWN_VIEW, DOWN), "list", DOWN_VIEW, Some(DOWN));
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    assert_eq!(
        w.send(&[began, first]),
        [
            "list wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "list wheel 1 at 50 50 Changed"
        ]
    );
    w.phases.lease().body_mut::<Pad>(list).unwrap().scrolls = Some(EDGE);
    assert_eq!(w.send(&rest), rest_to("list", 0.0, 1.0, 50.0, 50.0));
    w.phases.lease().body_mut::<Pad>(list).unwrap().scrolls = Some(DOWN);
    w.send(&[began, first]);
    w.phases.lease().body_mut::<Pad>(list).unwrap().scrolls = Some(EDGE);
    assert_eq!(
        w.send(&[Input::Cancel { stamp: stamp() }]),
        ["list wheel 0 at 50 50 Cancelled"],
        "the OS's cancel"
    );
}

/// A scroller that comes under the pointer during a sequence takes none
/// of it: begun over the page, with the pointer over the list from before
/// the first move, the page keeps it to its end.
#[test]
fn a_scroller_that_comes_under_the_pointer_takes_no_sequence() {
    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "list", DOWN_VIEW, Some(DOWN));
    w.send(&[mv(10.0, 10.0)]);
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    assert_eq!(w.send(&[began]), ["page wheel 0 at 10 10 Began"]);
    w.send(&[mv(150.0, 150.0)]);
    assert_eq!(w.send(&[first]), ["page wheel 1 at 150 150 Changed"]);
    assert_eq!(w.send(&rest), rest_to("page", 0.0, 1.0, 150.0, 150.0));
}

/// A wheel on an axis a node cannot scroll passes it on: a gesture across
/// a list that scrolls only down goes to the board that scrolls across;
/// one down stays on the list.
#[test]
fn a_wheel_across_passes_a_list_that_scrolls_down() {
    let (mut w, _, _) = page_over((ACROSS_VIEW, ACROSS), "list", DOWN_VIEW, Some(DOWN));
    let log = send_each(&mut w, &gesture(2.0, 0.0));
    assert_eq!(
        Win::only(&log, "list"),
        [
            "list wheel 0 at 50 50 Began",
            "list wheel 2,0 at 50 50 Changed"
        ]
    );
    let page = Win::only(&log, "page");
    assert_eq!(
        page[..2],
        [
            "page wheel 0 at 150 150 Began",
            "page wheel 2,0 at 150 150 Changed"
        ]
    );
    assert_eq!(page[2..], rest_to("page", 2.0, 0.0, 150.0, 150.0));
    let log = send_each(&mut w, &gesture(0.0, 2.0));
    assert_eq!(
        Win::only(&log, "page"),
        ["page wheel 0 at 150 150 Began"],
        "down: {log:?}"
    );
}

/// The first moving wheel is cut to its dominant axis, the vertical on a
/// tie; the node that takes it so keeps the sequence and hears the rest
/// whole. Over a strip that scrolls only across (a tab bar), a mostly
/// vertical gesture goes to the page, and a mostly horizontal one stays on
/// the strip.
#[test]
fn the_first_moving_wheel_picks_by_its_dominant_axis() {
    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "strip", ACROSS_VIEW, Some(ACROSS));
    let changed = |dx: f32, dy: f32| swipe(dx, dy, WheelPhase::Changed);
    let began = swipe(0.0, 0.0, WheelPhase::Began);
    let end = swipe(0.0, 0.0, WheelPhase::Cancelled);
    assert_eq!(
        send_each(&mut w, &[began, changed(1.0, 3.0), changed(1.0, 3.0), end]),
        [
            "strip wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "strip wheel 3 at 50 50 Changed",
            "page wheel 3 at 150 150 Changed",
            "page wheel 1,3 at 150 150 Changed",
            "page wheel 0 at 150 150 Cancelled"
        ],
        "mostly down"
    );
    assert_eq!(
        send_each(&mut w, &[began, changed(3.0, 1.0), changed(3.0, 1.0), end]),
        [
            "strip wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "strip wheel 3,0 at 50 50 Changed",
            "strip wheel 3,1 at 50 50 Changed",
            "strip wheel 0 at 50 50 Cancelled"
        ],
        "mostly across"
    );
    let log = send_each(&mut w, &[began, changed(-2.0, 2.0), end]);
    assert_eq!(
        Win::only(&log, "Changed"),
        [
            "strip wheel 2 at 50 50 Changed",
            "page wheel 2 at 150 150 Changed"
        ],
        "a tie"
    );
    let log = send_each(&mut w, &[began, changed(-3.0, 1.0), end]);
    assert_eq!(
        Win::only(&log, "Changed"),
        ["strip wheel -3,0 at 50 50 Changed"],
        "mostly back across"
    );
}

/// A node that uses the wheel on purpose takes it as a scroller does: a
/// chart's zoom over the page takes the whole gesture, its still start
/// too, with no axis flag, and the page hears none of it.
#[test]
fn a_deliberate_wheel_consumer_keeps_the_sequence() {
    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "chart", HANDLES, None);
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    assert_eq!(
        w.send(&[began, first]),
        [
            "chart wheel 0 at 50 50 Began",
            "chart wheel 1 at 50 50 Changed"
        ]
    );
    assert_eq!(w.send(&rest), rest_to("chart", 0.0, 1.0, 50.0, 50.0));
}

/// When no node takes the first moving wheel, the innermost scroller it
/// reached keeps the sequence, every scroller there being at its edge,
/// so it can show the edge: the list, over a page at its edge, though the
/// page can scroll again later; over a label, the page. With no scroller
/// on the way, the rest goes nowhere, and the next gesture begins afresh.
#[test]
fn with_every_scroller_at_its_edge_the_innermost_keeps_the_sequence() {
    let (mut w, page, _) = page_over((DOWN_VIEW, EDGE), "list", DOWN_VIEW, Some(EDGE));
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    w.send(&[began, first]);
    w.phases.lease().body_mut::<Pad>(page).unwrap().scrolls = Some(DOWN);
    assert_eq!(w.send(&rest), rest_to("list", 0.0, 1.0, 50.0, 50.0));

    let (mut w, _, _) = page_over((DOWN_VIEW, EDGE), "label", TAKES, None);
    let log = send_each(&mut w, &gesture(0.0, 1.0));
    assert_eq!(
        Win::only(&log, "label"),
        [
            "label wheel 0 at 50 50 Began",
            "label wheel 1 at 50 50 Changed"
        ]
    );
    assert_eq!(
        Win::only(&log, "page")[2..],
        rest_to("page", 0.0, 1.0, 150.0, 150.0),
        "over a label: {log:?}"
    );

    // A scroller without `POINTER` gets no wheel, so it keeps none.
    let unhit = As {
        flags: NodeFlags::SCROLLS_Y,
        ..PLAIN
    };
    let (mut w, _, _) = page_over((unhit, EDGE), "label", TAKES, None);
    assert_eq!(
        send_each(&mut w, &gesture(0.0, 1.0)),
        [
            "label wheel 0 at 50 50 Began",
            "label wheel 1 at 50 50 Changed"
        ],
        "a scroller without POINTER"
    );

    let (mut w, _, _) = page_over((TAKES, EDGE), "label", TAKES, None);
    assert_eq!(
        w.send(&[began, first]),
        [
            "label wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "label wheel 1 at 50 50 Changed",
            "page wheel 1 at 150 150 Changed"
        ]
    );
    assert!(w.send(&rest).is_empty(), "no scroller");
    assert_eq!(
        w.send(&[began]),
        [
            "label wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began"
        ],
        "the next gesture"
    );
}

/// The fallback keeps to the first move's axis: a gesture down over a
/// strip that scrolls across, in a page at its edge, stays with the page,
/// not the strip; a gesture across a list in a board at its edge stays
/// with the board.
#[test]
fn the_innermost_scroller_on_the_moves_axis_keeps_the_sequence() {
    let (mut w, _, _) = page_over((DOWN_VIEW, EDGE), "strip", ACROSS_VIEW, Some(EDGE));
    let log = send_each(&mut w, &gesture(0.0, 1.0));
    assert_eq!(
        Win::only(&log, "strip"),
        [
            "strip wheel 0 at 50 50 Began",
            "strip wheel 1 at 50 50 Changed"
        ]
    );
    assert_eq!(
        Win::only(&log, "page")[2..],
        rest_to("page", 0.0, 1.0, 150.0, 150.0),
        "down: {log:?}"
    );
    let (mut w, _, _) = page_over((ACROSS_VIEW, EDGE), "list", DOWN_VIEW, Some(EDGE));
    let log = send_each(&mut w, &gesture(1.0, 0.0));
    assert_eq!(
        Win::only(&log, "list"),
        [
            "list wheel 0 at 50 50 Began",
            "list wheel 1,0 at 50 50 Changed"
        ]
    );
    assert_eq!(
        Win::only(&log, "page")[2..],
        rest_to("page", 1.0, 0.0, 150.0, 150.0),
        "across: {log:?}"
    );
}

/// A capture ends a sequence that has no node yet: fingers resting over
/// the list, then a press on the grip. The `Cancelled` goes up from the
/// node it began over, and the rest reaches no node, during the capture
/// and after it.
#[test]
fn a_capture_ends_a_sequence_before_its_first_move() {
    let (mut w, _) = list_grip_pane();
    w.send(&[mv(50.0, 50.0)]);
    assert_eq!(
        w.send(&[scroll(0.0, WheelPhase::Began)]),
        ["list wheel 0 at 50 50 Began"]
    );
    let log = w.send(&[mv(350.0, 50.0), down(350.0, 50.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["list wheel 0 at 350 50 Cancelled"]
    );
    assert!(
        w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty(),
        "during the capture"
    );
    w.send(&[up(350.0, 50.0), mv(50.0, 50.0)]);
    assert!(
        w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty(),
        "after it"
    );
}

/// Momentum that opens a sequence of its own picks its node as a first
/// move does, by a hit test: over a list at its edge in a page at its
/// edge, the list keeps it, the innermost scroller; over a strip that
/// scrolls across, a mostly vertical one goes to the page.
#[test]
fn momentum_of_its_own_picks_its_node_as_a_first_move_does() {
    let (mut w, page, _) = page_over((DOWN_VIEW, EDGE), "list", DOWN_VIEW, Some(EDGE));
    assert_eq!(
        w.send(&[swipe(0.0, 1.0, WheelPhase::MomentumBegan)]),
        [
            "list wheel 1 at 50 50 MomentumBegan",
            "page wheel 1 at 150 150 MomentumBegan"
        ]
    );
    w.phases.lease().body_mut::<Pad>(page).unwrap().scrolls = Some(DOWN);
    let rest = [
        swipe(0.0, 1.0, WheelPhase::Momentum),
        swipe(0.0, 0.0, WheelPhase::MomentumEnded),
    ];
    assert_eq!(
        send_each(&mut w, &rest),
        [
            "list wheel 1 at 50 50 Momentum",
            "list wheel 0 at 50 50 MomentumEnded"
        ]
    );
    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "strip", ACROSS_VIEW, Some(ACROSS));
    let momentum = [
        swipe(1.0, 3.0, WheelPhase::MomentumBegan),
        swipe(1.0, 3.0, WheelPhase::Momentum),
    ];
    assert_eq!(
        send_each(&mut w, &momentum),
        [
            "strip wheel 3 at 50 50 MomentumBegan",
            "page wheel 3 at 150 150 MomentumBegan",
            "page wheel 1,3 at 150 150 Momentum"
        ]
    );
}

/// Under a capture, a first move the captor passes on stays with it when
/// it scrolls on that axis, after the capture too; a captor that does not
/// scroll drops the sequence. So does a first move that comes after the
/// capture ended, to the captor alone, of a sequence begun with a still
/// wheel under it.
#[test]
fn a_captor_that_scrolls_keeps_a_first_move_it_passes_on() {
    for (how, kept) in [(DOWN_VIEW, true), (TAKES, false)] {
        for still in [false, true] {
            let mut w = Win::new();
            let root = w.root();
            let grip = w.add(root, "grip", [100.0, 100.0, 100.0, 100.0], how);
            w.frame();
            grabs_at_drag(&mut w, grip);
            w.send(&[mv(150.0, 150.0), down(150.0, 150.0), mv(180.0, 150.0)]);
            assert_eq!(w.phases.captor(), Some(grip), "it took the pointer");
            let dy = if still { 0.0 } else { 1.0 };
            assert_eq!(
                w.send(&[swipe(0.0, dy, WheelPhase::Began)]),
                [format!("grip wheel {dy} at 80 50 Began")]
            );
            w.send(&[up(180.0, 150.0), mv(400.0, 400.0)]);
            let changed = swipe(0.0, 1.0, WheelPhase::Changed);
            if still {
                // The first move comes after the capture, to the grip alone.
                assert_eq!(
                    w.send(&[changed]),
                    ["grip wheel 1 at 300 300 Changed"],
                    "the first move"
                );
            }
            let want: &[&str] = if kept {
                &["grip wheel 1 at 300 300 Changed"]
            } else {
                &[]
            };
            assert_eq!(
                w.send(&[changed]),
                want,
                "scrolls: {kept}, a still Began: {still}"
            );
        }
    }
}

/// `node` takes the pointer at its drag's start and passes every wheel
/// on.
fn grabs_at_drag(w: &mut Win, node: NodeId) {
    let mut lease = w.phases.lease();
    let pad = lease.body_mut::<Pad>(node).unwrap();
    (pad.drags, pad.only) = (true, "drag");
}

/// A sequence begun under a capture keeps to the captor alone, never to
/// its ancestors, though the captor passes every wheel on: its first move
/// after the capture ends reaches the knob alone, and the knob, which does
/// not scroll, keeps nothing; the OS's cancel before the first move, and
/// a capture handed on before it, reach the captor alone. The page around
/// it, which can scroll, hears none of it, nor the rest of a sequence
/// whose captor unmounted.
#[test]
fn a_sequence_begun_under_a_capture_keeps_to_the_captor_alone() {
    let began = swipe(0.0, 0.0, WheelPhase::Began);
    let changed = swipe(0.0, 1.0, WheelPhase::Changed);
    let (mut w, _, knob) = page_over((DOWN_VIEW, DOWN), "knob", TAKES, None);
    grabs_at_drag(&mut w, knob);
    w.send(&[down(150.0, 150.0), mv(180.0, 150.0)]);
    assert_eq!(w.phases.captor(), Some(knob));
    assert_eq!(w.send(&[began]), ["knob wheel 0 at 80 50 Began"]);
    w.send(&[up(180.0, 150.0)]);
    assert_eq!(
        w.send(&[changed]),
        ["knob wheel 1 at 80 50 Changed"],
        "the first move, after the capture"
    );
    assert!(w.send(&[changed]).is_empty(), "no node kept it");

    let (mut w, _, knob) = page_over((DOWN_VIEW, DOWN), "knob", TAKES, None);
    grabs_at_drag(&mut w, knob);
    w.send(&[down(150.0, 150.0), mv(180.0, 150.0), began]);
    let log = w.send(&[Input::Cancel { stamp: stamp() }]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["knob wheel 0 at 80 50 Cancelled"],
        "the OS's cancel"
    );

    let mut w = Win::new();
    let root = w.root();
    let page = w.add(root, "page", [0.0, 0.0, 500.0, 500.0], DOWN_VIEW);
    let board = w.add(page, "board", [50.0, 50.0, 300.0, 300.0], CAPTURES);
    let card = w.add(board, "card", [50.0, 50.0, 100.0, 100.0], TAKES);
    w.frame();
    w.phases.lease().body_mut::<Pad>(page).unwrap().scrolls = Some(DOWN);
    w.phases.lease().body_mut::<Pad>(board).unwrap().scrolls = Some(EDGE);
    grabs_at_drag(&mut w, card);
    w.send(&[mv(150.0, 150.0), down(150.0, 150.0)]);
    assert_eq!(w.phases.captor(), Some(board));
    assert_eq!(w.send(&[began]), ["board wheel 0 at 100 100 Began"]);
    let log = w.send(&[mv(180.0, 150.0)]);
    assert_eq!(
        Win::only(&log, "wheel"),
        ["board wheel 0 at 130 100 Cancelled"],
        "a capture handed on"
    );
    assert_eq!(w.phases.captor(), Some(card));

    let (mut w, _, knob) = page_over((DOWN_VIEW, DOWN), "knob", TAKES, None);
    grabs_at_drag(&mut w, knob);
    w.send(&[
        down(150.0, 150.0),
        mv(180.0, 150.0),
        began,
        up(180.0, 150.0),
    ]);
    w.phases.lease().unmount(knob).unwrap();
    assert_eq!(
        send_each(&mut w, &[changed, changed]),
        ["knob leave"],
        "the captor unmounted: it hears only its Leave, as a hovered node \
         that unmounted (F-819)"
    );
}

/// A begun node that unmounts before the first move was only the leaf
/// under the pointer: the first move begins again by a hit test, and the
/// page under the pointer takes it and keeps the rest. With the pointer
/// out of the window, the rest goes nowhere; so does an end, and so does
/// the rest after a still wheel over nothing, though a pane comes under
/// the pointer.
#[test]
fn a_begun_leaf_that_unmounts_lets_the_sequence_begin_again() {
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    let (mut w, _, row) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    assert_eq!(
        w.send(&[began]),
        [
            "row wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began"
        ]
    );
    w.phases.lease().unmount(row).unwrap();
    // The row was hovered: it hears its `Leave` first (F-819).
    assert_eq!(
        w.send(&[first]),
        ["row leave", "page wheel 1 at 150 150 Changed"]
    );
    assert_eq!(w.send(&rest), rest_to("page", 0.0, 1.0, 150.0, 150.0));

    let (mut w, _, row) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    w.send(&[began, Input::Leave { stamp: stamp() }]);
    w.phases.lease().unmount(row).unwrap();
    assert!(w.send(&[first]).is_empty(), "the pointer out of the window");
    w.send(&[mv(150.0, 150.0)]);
    assert!(send_each(&mut w, &rest).is_empty(), "the pointer back");
    assert_eq!(
        w.send(&[began]),
        ["page wheel 0 at 150 150 Began"],
        "the next gesture"
    );

    let (mut w, _, row) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    w.send(&[began]);
    w.phases.lease().unmount(row).unwrap();
    assert_eq!(
        w.send(&[swipe(0.0, 0.0, WheelPhase::Cancelled)]),
        ["row leave"],
        "an end goes nowhere; the hovered row hears its Leave (F-819)"
    );

    let (mut w, _, row) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    assert_eq!(
        send_each(&mut w, &[began, mv(700.0, 700.0)]),
        [
            "row wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began",
            "row leave",
            "page leave"
        ]
    );
    w.phases.lease().unmount(row).unwrap();
    assert!(
        w.send(&[swipe(0.0, 0.0, WheelPhase::Changed)]).is_empty(),
        "a still wheel over nothing"
    );
    let root = w.root();
    let pane = w.add(root, "pane", [600.0, 600.0, 200.0, 200.0], DOWN_VIEW);
    w.frame();
    w.phases.lease().body_mut::<Pad>(pane).unwrap().scrolls = Some(DOWN);
    w.send(&[mv(700.0, 700.0)]);
    assert!(
        w.send(&[first]).is_empty(),
        "a pane that came under the pointer"
    );
}

/// A sequence that begins with the pointer out of the window goes
/// nowhere, though the pointer comes in during it, over a page that can
/// scroll; so does momentum that opens a sequence of its own; and a
/// sequence that begins so ends one kept before it, which a host that
/// ends each sequence does first. The next sequence begins afresh.
#[test]
fn a_sequence_that_begins_with_the_pointer_out_goes_nowhere() {
    let [began, first, rest @ ..] = gesture(0.0, 1.0);
    let leave = Input::Leave { stamp: stamp() };
    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    let log = w.send(&[leave, began]);
    assert!(Win::only(&log, "wheel").is_empty(), "{log:?}");
    w.send(&[mv(150.0, 150.0)]);
    assert!(send_each(&mut w, &[first]).is_empty(), "the pointer in");
    assert!(send_each(&mut w, &rest).is_empty(), "the rest");
    assert_eq!(
        w.send(&[began]),
        [
            "row wheel 0 at 50 50 Began",
            "page wheel 0 at 150 150 Began"
        ],
        "the next gesture"
    );

    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    send_each(&mut w, &[began, first]);
    send_each(&mut w, &[leave, began, mv(150.0, 150.0)]);
    assert!(
        send_each(&mut w, &[first]).is_empty(),
        "the page kept the sequence before"
    );

    let (mut w, _, _) = page_over((DOWN_VIEW, DOWN), "row", TAKES, None);
    w.send(&[leave, swipe(0.0, 1.0, WheelPhase::MomentumBegan)]);
    w.send(&[mv(150.0, 150.0)]);
    assert!(
        w.send(&[swipe(0.0, 1.0, WheelPhase::Momentum)]).is_empty(),
        "momentum of its own"
    );
}

/// The deadline and focus checks run only while armed: from a first down
/// to the end of the dispatch that ends its press; for a press on nothing,
/// that dispatch only; never for a move alone.
#[test]
fn only_a_press_or_a_focus_ask_arms_the_checks() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "pad", [100.0, 100.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[mv(150.0, 150.0)]);
    assert!(!w.phases.armed(), "a move");
    w.send(&[down(150.0, 150.0)]);
    assert!(w.phases.armed(), "a press in progress");
    w.send(&[mv(151.0, 150.0)]);
    assert!(w.phases.armed(), "still pressed");
    w.send(&[up(151.0, 150.0)]);
    assert!(!w.phases.armed(), "its click ended it");
    w.send(&[down(500.0, 500.0)]);
    assert!(!w.phases.armed(), "a press on nothing");
    w.send(&[up(500.0, 500.0), down(150.0, 150.0)]);
    assert!(w.phases.armed());
    w.send(&[Input::Cancel { stamp: stamp() }]);
    assert!(!w.phases.armed(), "a cancel ended it");
}

/// A press on a node its parent hides mid-press ends at the hover re-test
/// after the frame that hid it, as on an unmount, and the node, still
/// mounted, hears the cancel: its capture ends, the rest of the press
/// reaches it no more, and the up is swallowed with no click (F-619).
#[test]
fn a_press_on_a_node_hidden_mid_press_is_cancelled() {
    let mut w = Win::new();
    let root = w.root();
    let pane = w.add(root, "pane", [0.0, 0.0, 500.0, 500.0], PLAIN);
    w.add(pane, "knob", [100.0, 100.0, 100.0, 50.0], CAPTURES);
    w.frame();
    // The re-test after the mounts' frame: the hide's frame restructures
    // nothing, so only the hide's own flag brings the re-test to the press.
    w.phases.rehover(w.now);
    assert_eq!(
        w.send(&[down(110.0, 110.0)]),
        ["knob enter", "knob down 10 10"]
    );
    w.hide(pane, 0, true);
    w.frame();
    assert!(w.take().is_empty(), "until the re-test");
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["knob cancel", "knob leave"]);
    assert_eq!(w.phases.captor(), None);
    assert!(
        w.send(&[mv(120.0, 110.0), up(120.0, 110.0)]).is_empty(),
        "no move, no up, no click"
    );
}

/// A press that became a drag goes on when its source hides itself, as a
/// dashboard hides the tile it drags while a ghost follows the pointer:
/// the capture holds, the moves and the wheel sequence it keeps reach the
/// hidden tile, and the drag ends at its up, the drop, with no cancel
/// (F-619).
#[test]
fn a_drag_whose_source_hides_goes_on_to_its_drop() {
    let mut w = Win::new();
    let root = w.root();
    let pane = w.add(root, "pane", [0.0, 0.0, 500.0, 500.0], PLAIN);
    let tile = w.add(pane, "tile", [100.0, 100.0, 100.0, 50.0], HANDLES);
    w.phases.lease().body_mut::<Pad>(tile).unwrap().drags = true;
    w.frame();
    w.phases.rehover(w.now);
    w.send(&[down(110.0, 110.0)]);
    assert_eq!(
        w.send(&[mv(120.0, 110.0)]),
        ["tile drag 10 10 to 20 10", "tile move 20 10"]
    );
    assert_eq!(w.send(&[scroll(1.0, WheelPhase::Began)]).len(), 1);
    w.hide(pane, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    assert!(w.take().is_empty(), "no cancel");
    assert_eq!(w.phases.captor(), Some(tile));
    assert_eq!(w.send(&[scroll(1.0, WheelPhase::Changed)]).len(), 1);
    assert_eq!(
        w.send(&[mv(300.0, 300.0), up(300.0, 300.0)]),
        ["tile move 200 200", "tile up 200 200", "tile leave"],
        "the drop, then the chain re-tested"
    );
    assert_eq!(w.phases.captor(), None);
}

/// A wheel sequence whose node its parent hides mid-sequence ends at the
/// hover re-test after that frame: the node hears `Cancelled`, as when the
/// OS takes the pointer, and the rest of the sequence goes nowhere; shown
/// again, the next sequence reaches it (F-619).
#[test]
fn a_scroll_on_a_node_hidden_mid_sequence_ends() {
    let mut w = Win::new();
    let root = w.root();
    let pane = w.add(root, "pane", [0.0, 0.0, 500.0, 500.0], PLAIN);
    w.add(pane, "list", [0.0, 0.0, 400.0, 400.0], HANDLES);
    w.frame();
    w.phases.rehover(w.now);
    w.send(&[mv(150.0, 150.0)]);
    w.take();
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["list wheel 1 at 150 150 Began"]
    );
    w.hide(pane, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(
        w.take(),
        ["list wheel 0 at 150 150 Cancelled", "list leave"]
    );
    for phase in [
        WheelPhase::Changed,
        WheelPhase::Ended,
        WheelPhase::MomentumBegan,
        WheelPhase::Momentum,
        WheelPhase::MomentumEnded,
    ] {
        assert!(w.send(&[scroll(1.0, phase)]).is_empty(), "{phase:?}");
    }
    w.hide(pane, 0, false);
    w.frame();
    w.phases.rehover(w.now);
    w.take();
    assert_eq!(
        w.send(&[scroll(1.0, WheelPhase::Began)]),
        ["list wheel 1 at 150 150 Began"]
    );
}

/// A wheel sequence begun with no motion yet (a trackpad's touch) on a node
/// its parent hides ends too: the node it began over hears `Cancelled`, and
/// the rest of the sequence goes nowhere (F-619).
#[test]
fn a_scroll_begun_with_no_motion_on_a_hidden_node_ends() {
    let mut w = Win::new();
    let root = w.root();
    let pane = w.add(root, "pane", [0.0, 0.0, 500.0, 500.0], PLAIN);
    w.add(pane, "list", [0.0, 0.0, 400.0, 400.0], HANDLES);
    w.frame();
    w.phases.rehover(w.now);
    w.send(&[mv(150.0, 150.0)]);
    w.take();
    w.send(&[scroll(0.0, WheelPhase::Began)]);
    w.hide(pane, 0, true);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(
        w.take(),
        ["list wheel 0 at 150 150 Cancelled", "list leave"]
    );
    assert!(w.send(&[scroll(1.0, WheelPhase::Changed)]).is_empty());
}
