//! The core's hooks for the controls a window shows once (a tooltip host,
//! a toast host): the user's last press and wheel and the window's last
//! blur ([`Lease::last_input`]), whether an `Enter` came from the
//! pointer's own input ([`EventCx::hover_by_move`]), a window's one value
//! of a type ([`Lease::window_state`]), a Build's call at the next
//! dispatch ([`BuildCx::hear_next`]), the clock a Build reads
//! ([`BuildCx::dispatched_at`], [`BuildCx::covered_epoch`]) and whether a
//! handler's window is covered ([`EventCx::covered`]). The room a pop-up
//! may use and the call that waits for the modal pop-ups to close are
//! tested with the pop-ups (`popup_tests`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::dispatch_tests::{As, DELTA, HANDLES, PLAIN, Pad, Win, down, mv, stamp, up, wheel};
use super::focus_tests::text;
use super::*;
use crate::input::{BlurCause, Command, Input, Key, Modifiers, Pass, Text, TextInput};
use crate::overlay::PopupStats;

type Lines = Arc<Mutex<Vec<String>>>;

/// A tooltip host's value, as a window keeps it.
#[derive(Debug, PartialEq)]
struct Host(u32);

/// Another window value, of another type.
#[derive(Debug, PartialEq)]
struct Other(&'static str);

/// A sized node that takes the pointer and logs its `Enter` and `Leave`,
/// with whether the pointer's own input brought them; a gripping one
/// takes a press on it and holds the pointer.
struct Spot {
    name: &'static str,
    size: Size,
    log: Lines,
    grips: bool,
}

impl Body for Spot {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.size
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let what = match event {
            Event::Enter => "enter",
            Event::Leave => "leave",
            Event::Down { .. } if self.grips => {
                cx.capture();
                return Handled::Yes;
            }
            _ => return Handled::No,
        };
        let by = if cx.hover_by_move() {
            "by move"
        } else {
            "by re-test"
        };
        self.log
            .lock()
            .unwrap()
            .push(format!("{} {what} {by}", self.name));
        Handled::No
    }
}

/// A node whose every Build asks for a call ([`BuildCx::hear_next`]) and
/// that logs its Builds and what it hears; with `again`, hearing marks its
/// own Build, so it asks in every frame. Hearing unmounts `unmounts` and
/// asks the focus for `focuses`, when set.
struct Asker {
    log: Lines,
    again: bool,
    unmounts: Option<NodeId>,
    focuses: Option<NodeId>,
}

impl Body for Asker {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.log.lock().unwrap().push("asker built".to_owned());
        assert!(cx.hear_next(), "the list has room");
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Deadline { at } = event else {
            return Handled::No;
        };
        assert_eq!(cx.pass(), Pass::Direct, "to its node alone");
        assert_eq!(*at, cx.now(), "at the dispatch's clock sample");
        self.log.lock().unwrap().push("asker heard".to_owned());
        if let Some(node) = self.unmounts {
            cx.lease().unmount(node).unwrap();
        }
        if let Some(node) = self.focuses {
            cx.lease().focus(Some(node));
        }
        if self.again {
            let node = cx.node();
            cx.lease().dirty(node, LaneBits::from_bits(1 << BUILD));
        }
        Handled::Yes
    }
}

/// A host whose Build keeps its value for the window, as a tooltip host
/// does from its first Build.
struct HostBody;

impl Body for HostBody {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        assert!(matches!(cx.set_window_state(Host(7)), Ok(None)));
        assert_eq!(cx.window_state::<Host>(), Some(&Host(7)));
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }
}

/// Mount `body` under the window's root at `at`.
fn mount_at(w: &mut Win, at: [f32; 2], flags: NodeFlags, body: impl Body) -> NodeId {
    let root = w.root();
    let spec = MountSpec {
        flags,
        ..MountSpec::new(NodeKind::new(1))
    };
    let mut lease = w.phases.lease();
    let node = lease
        .mount(Some(root), At::End, spec, body)
        .expect("the root takes it");
    lease.body_mut::<Pad>(root).expect("the root").kids.push(at);
    node
}

/// A [`Spot`] at `[x, y, width, height]`.
fn spot(w: &mut Win, name: &'static str, [x, y, width, height]: [f32; 4]) -> NodeId {
    let body = Spot {
        name,
        size: Size::new(width, height),
        log: Arc::clone(&w.log),
        grips: false,
    };
    mount_at(w, [x, y], NodeFlags::POINTER, body)
}

/// A gripping [`Spot`] at `[x, y, width, height]`.
fn grip(w: &mut Win, name: &'static str, [x, y, width, height]: [f32; 4]) -> NodeId {
    let body = Spot {
        name,
        size: Size::new(width, height),
        log: Arc::clone(&w.log),
        grips: true,
    };
    mount_at(w, [x, y], NodeFlags::POINTER, body)
}

/// A node that logs the call it hears ([`Lease::hear_after_modal`]).
struct Waiter {
    log: Lines,
}

impl Body for Waiter {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if !matches!(event, Event::Deadline { .. }) {
            return Handled::No;
        }
        self.log.lock().unwrap().push("waiter heard".to_owned());
        Handled::Yes
    }
}

/// An [`Asker`] at the window's origin.
fn asker(w: &mut Win, again: bool) -> NodeId {
    let body = Asker {
        log: Arc::clone(&w.log),
        again,
        unmounts: None,
        focuses: None,
    };
    mount_at(w, [0.0, 0.0], NodeFlags::NONE, body)
}

/// Place the root's child `k` (by order) at `at` from the next frame.
fn place_kid(w: &mut Win, k: usize, at: [f32; 2]) {
    let root = w.root();
    let mut lease = w.phases.lease();
    lease.body_mut::<Pad>(root).expect("the root").kids[k] = at;
    lease.dirty(root, LaneBits::from_bits(1 << PLACE));
}

fn key(pressed: bool) -> Input {
    Input::Key {
        key: Key::Character('a'),
        code: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }
}

/// A menu's command, as a click in the menu bar sends it.
fn menu_command() -> Input {
    Input::Command {
        command: Command::Undo,
        text: Text::EMPTY,
        seen: 0,
        repeat: false,
        stamp: stamp(),
    }
}

fn last(w: &mut Win) -> LastInput {
    w.phases.lease().last_input()
}

/// The user's last press and wheel and the window's last blur, as a
/// tooltip host reads them: a press on a control under the pointer, a
/// key's press and a menu's command each move the press's time; a wheel
/// moves only the wheel's; a plain move, a release and a key's release
/// move neither; the window losing key, whatever took it, moves only the
/// blur's and is no user activity. A button held reads as held until its
/// release.
#[test]
fn last_input_tells_a_press_from_a_wheel() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "button", [10.0, 10.0, 100.0, 50.0], HANDLES);
    w.frame();
    // The window's cold side, which a tooltip host's value makes.
    assert!(matches!(
        w.phases.lease().set_window_state(Host(1)),
        Ok(None)
    ));
    let t0 = w.now;
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    assert_eq!(last(&mut w), LastInput::default());

    w.now = at(1);
    w.send(&[mv(20.0, 20.0)]);
    assert_eq!(last(&mut w), LastInput::default(), "a plain move");

    w.now = at(2);
    w.send(&[down(20.0, 20.0)]);
    let pressed = LastInput {
        press: Some(at(2)),
        wheel: None,
        blur: None,
        button_down: true,
    };
    assert_eq!(last(&mut w), pressed, "a press on the button");

    w.now = at(3);
    w.send(&[up(20.0, 20.0)]);
    let released = LastInput {
        button_down: false,
        ..pressed
    };
    assert_eq!(last(&mut w), released, "a release");

    w.now = at(4);
    w.send(&[wheel(1.0)]);
    let wheeled = LastInput {
        wheel: Some(at(4)),
        ..released
    };
    assert_eq!(last(&mut w), wheeled, "a wheel moves its own time only");

    w.now = at(5);
    w.send(&[key(true)]);
    assert_eq!(last(&mut w).press, Some(at(5)), "a key's press");
    w.now = at(6);
    w.send(&[key(false)]);
    assert_eq!(last(&mut w).press, Some(at(5)), "its release");

    w.now = at(7);
    w.send(&[menu_command()]);
    let commanded = LastInput {
        press: Some(at(7)),
        ..wheeled
    };
    assert_eq!(last(&mut w), commanded, "a menu's command");

    // F-1065: the window losing key, to one of its own panels, its own
    // sheet or anything else, moves its own time only, and is no user
    // activity.
    for (ms, cause) in [
        (8, BlurCause::OwnPanel),
        (9, BlurCause::OwnSheet),
        (10, BlurCause::Elsewhere),
    ] {
        w.now = at(ms);
        w.send(&[Input::Blur {
            stamp: stamp(),
            cause,
        }]);
        let blurred = LastInput {
            blur: Some(at(ms)),
            ..commanded
        };
        assert_eq!(last(&mut w), blurred, "{cause:?}: a blur");
        assert_eq!(
            w.phases.input.last_user_activity,
            Some(at(7)),
            "{cause:?}: no activity"
        );
    }
}

/// A sized node that takes the pointer and logs, at its `Enter`, whether
/// a wheel or a blur of its own dispatch came before it.
struct Reader {
    log: Lines,
}

impl Body for Reader {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(50.0, 50.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if !matches!(event, Event::Enter) {
            return Handled::No;
        }
        let now = cx.now();
        let input = cx.lease().last_input();
        self.log.lock().unwrap().push(format!(
            "enter: wheel {}, blur {}",
            input.wheel == Some(now),
            input.blur == Some(now)
        ));
        Handled::No
    }
}

/// F-1066 and F-1065: a wheel's time and a blur's are written as each is
/// handled, so the handlers of a later input of the same dispatch see
/// them (a tooltip's enter after a wheel waits, not warm). A later input
/// is one after a barrier: the queue hands a span's move on before its
/// wheel sum, so a move in the wheel's own span sees no wheel; a blur is
/// a barrier itself. Control: a move alone, in a dispatch of its own,
/// sees neither.
#[test]
fn a_wheel_and_a_blur_reach_the_handlers_after_them() {
    let mut w = Win::new();
    let body = Reader {
        log: Arc::clone(&w.log),
    };
    mount_at(&mut w, [100.0, 100.0], NodeFlags::POINTER, body);
    w.frame();
    assert!(matches!(
        w.phases.lease().set_window_state(Host(1)),
        Ok(None)
    ));
    let t0 = w.now;
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let out = mv(10.0, 10.0);

    w.now = at(1);
    assert_eq!(
        w.send(&[mv(110.0, 110.0)]),
        ["enter: wheel false, blur false"],
        "control"
    );
    w.send(&[out]);

    // A move in the wheel's own span: the queue hands the span's move on
    // before its wheel sum.
    w.now = at(2);
    assert_eq!(
        w.send(&[wheel(1.0), mv(110.0, 110.0)]),
        ["enter: wheel false, blur false"],
        "the span's move first"
    );
    w.send(&[out]);

    // A barrier between them (a modifier) keeps their order.
    w.now = at(3);
    let modifier = Input::Modifiers {
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    };
    assert_eq!(
        w.send(&[wheel(1.0), modifier, mv(110.0, 110.0)]),
        ["enter: wheel true, blur false"],
        "after a wheel"
    );
    w.send(&[out]);

    w.now = at(4);
    let blur = Input::Blur {
        stamp: stamp(),
        cause: BlurCause::Elsewhere,
    };
    assert_eq!(
        w.send(&[blur, mv(110.0, 110.0)]),
        ["enter: wheel false, blur true"],
        "after a blur"
    );
}

/// The hover re-test after a frame tells its `Enter` and `Leave` from the
/// pointer's own: content moved under a resting pointer, as a scroll
/// moves it, brings them by the re-test; the move that follows in the
/// same turn, before the next frame, brings them by move again.
#[test]
fn a_re_test_enter_is_not_by_move() {
    let mut w = Win::new();
    spot(&mut w, "near", [100.0, 100.0, 50.0, 50.0]);
    spot(&mut w, "far", [300.0, 300.0, 50.0, 50.0]);
    w.frame();
    assert_eq!(w.send(&[mv(110.0, 110.0)]), ["near enter by move"]);
    w.phases.rehover(w.now);
    assert!(w.take().is_empty(), "nothing moved");

    // The content moves under the resting pointer: the far spot comes
    // under it.
    place_kid(&mut w, 0, [500.0, 500.0]);
    place_kid(&mut w, 1, [100.0, 100.0]);
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["near leave by re-test", "far enter by re-test"]);

    assert_eq!(
        w.send(&[mv(510.0, 510.0)]),
        ["far leave by move", "near enter by move"],
        "the pointer's own move"
    );
}

/// F-994: a capture that the re-test after a frame ends gives back a
/// hover that reads as the re-test's ([`EventCx::hover_by_move`]): its
/// captor hidden (its parent stopped measuring it, `check_hidden`) or
/// unmounted (`check_live`), the pointer resting on it.
#[test]
fn a_capture_the_re_test_ends_gives_hover_by_re_test() {
    for unmount in [false, true] {
        let mut w = Win::new();
        spot(&mut w, "back", [0.0, 0.0, 500.0, 500.0]);
        let held = grip(&mut w, "grip", [100.0, 100.0, 50.0, 50.0]);
        w.frame();
        assert_eq!(w.send(&[mv(110.0, 110.0)]), ["grip enter by move"]);
        w.send(&[down(110.0, 110.0)]);
        assert_eq!(
            w.phases.captor(),
            Some(held),
            "control: it holds the pointer"
        );
        if unmount {
            w.phases.lease().unmount(held).expect("mounted");
        } else {
            let root = w.root();
            w.hide(root, 1, true);
        }
        w.frame();
        w.phases.rehover(w.now);
        assert_eq!(w.phases.captor(), None, "unmount {unmount}: its end");
        let log = w.take();
        assert!(
            log.contains(&"back enter by re-test".to_owned()),
            "unmount {unmount}: {log:?}"
        );
        assert!(
            log.iter().all(|line| line.ends_with("by re-test")),
            "unmount {unmount}: {log:?}"
        );
    }
}

/// F-994: a press the menu took and the text system's input each move
/// the press's time, as a key's press does; a composition kept as typed
/// (`Unmark`) does not.
#[test]
fn a_menus_take_and_text_are_presses() {
    let mut w = Win::new();
    assert!(matches!(
        w.phases.lease().set_window_state(Host(1)),
        Ok(None)
    ));
    let t0 = w.now;
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    w.now = at(1);
    w.send(&[Input::MenuTook { stamp: stamp() }]);
    assert_eq!(last(&mut w).press, Some(at(1)), "a press the menu took");
    w.now = at(2);
    w.send(&[text(TextInput::Insert {
        text: Text::EMPTY,
        typed: None,
        replace: None,
    })]);
    assert_eq!(last(&mut w).press, Some(at(2)), "text");
    w.now = at(3);
    w.send(&[text(TextInput::Unmark)]);
    assert_eq!(last(&mut w).press, Some(at(2)), "an unmark");
}

/// F-994: a call after the modals waits for a modal pop-up only. Beside a
/// `MODAL` root mounted outside the pop-ups (which `EventCx::modal`
/// counts), with no pop-up, the ask keeps nothing: the host acts now, and
/// no dispatch calls it.
#[test]
fn a_modal_root_outside_the_pop_ups_keeps_no_call() {
    let mut w = Win::new();
    let body = Waiter {
        log: Arc::clone(&w.log),
    };
    let node = mount_at(&mut w, [0.0, 0.0], NodeFlags::NONE, body);
    // A modal root takes the pointer and the keys too, as the table asks.
    let modal = As {
        flags: NodeFlags::MODAL | NodeFlags::KEYS | NodeFlags::POINTER,
        ..PLAIN
    };
    w.add_root("modal", modal);
    w.frame();
    w.take();
    assert!(w.phases.modal(), "control: the table counts it");
    assert!(
        !w.phases.lease().hear_after_modal(node),
        "no modal pop-up: act now"
    );
    assert!(!w.phases.wants_frame(), "nothing kept");
    for _ in 0..3 {
        assert!(w.send(&[]).is_empty(), "no call");
    }
}

/// A Build's call ([`BuildCx::hear_next`]) comes once, at the next
/// dispatch, with no input, in a window that never had a pop-up; then the
/// window idles. A fresh Build asks the same and hears once more, at a
/// dispatch with input this time.
#[test]
fn a_build_hears_the_next_dispatch_once() {
    let mut w = Win::new();
    let node = asker(&mut w, false);
    w.frame();
    assert_eq!(w.take(), ["asker built"]);
    assert_eq!(w.phases.popups(), PopupStats::default(), "no pop-up ever");
    assert!(w.phases.wants_frame(), "the call owes a dispatch");
    assert_eq!(w.send(&[]), ["asker heard"], "with no input");
    assert!(!w.phases.wants_frame(), "heard: nothing is owed");
    w.frame();
    w.phases.rehover(w.now);
    assert!(w.take().is_empty(), "no Build, so no ask");
    assert!(w.send(&[]).is_empty(), "once");
    assert!(!w.phases.wants_frame(), "the window idles");

    w.phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << BUILD));
    w.frame();
    assert_eq!(w.take(), ["asker built"]);
    assert!(w.phases.wants_frame(), "the fresh Build asked");
    assert_eq!(
        w.send(&[mv(500.0, 500.0)]),
        ["asker heard"],
        "before the input"
    );
    assert!(!w.phases.wants_frame());
    assert!(w.send(&[]).is_empty(), "once");
}

/// A hovered node a call's handler unmounts hears its `Leave` before
/// the focus that handler asked moves.
#[test]
fn a_hovered_node_a_calls_handler_unmounts_hears_leave_before_the_focus() {
    let mut w = Win::new();
    let s = spot(&mut w, "s", [100.0, 100.0, 50.0, 50.0]);
    let root = w.root();
    let focusable = As {
        flags: NodeFlags::FOCUSABLE,
        ..PLAIN
    };
    let f = w.add(root, "f", [300.0, 300.0, 10.0, 10.0], focusable);
    w.frame();
    assert_eq!(w.send(&[mv(120.0, 120.0)]), ["s enter by move"]);
    let body = Asker {
        log: Arc::clone(&w.log),
        again: false,
        unmounts: Some(s),
        focuses: Some(f),
    };
    mount_at(&mut w, [0.0, 0.0], NodeFlags::NONE, body);
    w.frame();
    assert_eq!(w.take(), ["asker built"]);
    let log = w.send(&[]);
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[0], "asker heard");
    assert!(log[1].starts_with("s leave"), "{log:?}");
    assert!(log[2].starts_with("f gained"), "{log:?}");
    assert_eq!(w.phases.focused(), Some(f));
}

/// A node whose call marks its Build again asks in every frame, so its
/// window would never idle: a debug build names it at its ninth frame in a
/// row.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "frames in a row")]
fn asking_in_every_frame_stops_a_debug_build() {
    let mut w = Win::new();
    asker(&mut w, true);
    for _ in 0..12 {
        w.frame();
        w.send(&[]);
    }
}

/// A window keeps one value a type ([`Lease::window_state`]): found by
/// type, changed in place, replaced by a second set (the first handed
/// back) and taken; another type is another value.
#[test]
fn a_window_keeps_one_value_a_type() {
    let mut w = Win::new();
    let mut lease = w.phases.lease();
    assert_eq!(lease.window_state::<Host>(), None);
    assert!(matches!(lease.set_window_state(Host(1)), Ok(None)));
    assert!(matches!(lease.set_window_state(Other("toasts")), Ok(None)));
    assert_eq!(lease.window_state::<Host>(), Some(&Host(1)));
    assert!(matches!(lease.set_window_state(Host(2)), Ok(Some(Host(1)))));
    lease.window_state_mut::<Host>().expect("set").0 += 1;
    assert_eq!(lease.window_state::<Host>().map(|host| host.0), Some(3));
    assert_eq!(lease.take_window_state::<Host>(), Some(Host(3)));
    assert_eq!(lease.window_state::<Host>(), None);
    assert_eq!(
        lease.window_state::<Other>().map(|other| other.0),
        Some("toasts")
    );
}

/// Keep eight values of eight types in the window: the most it keeps.
fn keep_eight_types(lease: &mut Lease<'_>) {
    assert!(matches!(lease.set_window_state(1_u8), Ok(None)));
    assert!(matches!(lease.set_window_state(1_u16), Ok(None)));
    assert!(matches!(lease.set_window_state(1_u32), Ok(None)));
    assert!(matches!(lease.set_window_state(1_u64), Ok(None)));
    assert!(matches!(lease.set_window_state(1_u128), Ok(None)));
    assert!(matches!(lease.set_window_state(1_i16), Ok(None)));
    assert!(matches!(lease.set_window_state(1_i32), Ok(None)));
    assert!(matches!(lease.set_window_state(1_i64), Ok(None)));
}

/// A window keeps eight types, framework services (the tooltip host, the
/// theme) among them: none is refused.
#[test]
fn a_window_keeps_eight_value_types() {
    let mut w = Win::new();
    let mut lease = w.phases.lease();
    keep_eight_types(&mut lease);
    assert_eq!(lease.window_state::<u8>(), Some(&1));
    assert_eq!(lease.window_state::<i64>(), Some(&1));
}

/// A ninth type is refused: handed back in a release build, a stop in a
/// debug one.
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "one a type"))]
fn a_ninth_window_value_type_is_refused() {
    let mut w = Win::new();
    let mut lease = w.phases.lease();
    keep_eight_types(&mut lease);
    assert!(matches!(lease.set_window_state(1_i8), Err(1)));
    assert_eq!(lease.window_state::<i8>(), None);
}

/// A button held through a cancel (the window lost the focus) still reads
/// as held, until its release.
#[test]
fn a_button_held_through_a_cancel_reads_held() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "button", [10.0, 10.0, 100.0, 50.0], HANDLES);
    w.frame();
    w.send(&[down(20.0, 20.0)]);
    w.send(&[Input::Blur {
        stamp: stamp(),
        cause: BlurCause::Elsewhere,
    }]);
    assert!(last(&mut w).button_down, "held through the cancel");
    w.send(&[up(20.0, 20.0)]);
    assert!(!last(&mut w).button_down, "released");
}

/// A node that asks in every frame the user drives (a drag that feeds a
/// toast) is no stop: a dispatch with the user's input starts the debug
/// build's count again.
#[test]
fn asking_in_every_frame_of_a_drag_is_no_stop() {
    let mut w = Win::new();
    asker(&mut w, true);
    for step in 0..12_u16 {
        w.frame();
        w.send(&[mv(f32::from(step), 0.0)]);
    }
}

/// A full list of calls first drops the nodes that left: a ninth asker
/// finds room once one of the eight has unmounted, and the eight mounted
/// ones hear once each.
#[test]
fn a_full_list_of_calls_drops_the_nodes_that_left() {
    let mut w = Win::new();
    let askers: Vec<_> = (0..MAX_HEARD).map(|_| asker(&mut w, false)).collect();
    w.frame();
    assert_eq!(w.take().len(), MAX_HEARD, "each built and asked");
    w.phases.lease().unmount(askers[0]).expect("mounted");
    asker(&mut w, false);
    w.frame();
    assert_eq!(w.take(), ["asker built"], "the ninth asked, and had room");
    let heard = w.send(&[]);
    assert_eq!(heard.len(), MAX_HEARD, "{heard:?}");
}

/// A host's Build keeps the window's value
/// ([`BuildCx::set_window_state`]), which a handler's lease then finds.
#[test]
fn a_build_sets_the_window_value() {
    let mut w = Win::new();
    mount_at(&mut w, [0.0, 0.0], NodeFlags::NONE, HostBody);
    w.frame();
    assert_eq!(w.phases.lease().window_state::<Host>(), Some(&Host(7)));
}

/// What a [`Stamper`]'s Builds read: the dispatch's clock and the covered
/// epoch, one pair a Build.
type Stamps = Arc<Mutex<Vec<(Instant, u32)>>>;

/// A node whose Build keeps the clock it reads ([`BuildCx::dispatched_at`])
/// with the covered epoch, and reads its constraints, so the frame that
/// first commits it builds it twice; while `spin` is above 0, each Build
/// under constraints marks its Build again, for the next frame. Its call
/// ([`Event::Deadline`], when `asks`) logs whether the window is covered
/// then.
struct Stamper {
    stamps: Stamps,
    spin: u8,
    asks: bool,
    log: Lines,
}

impl Body for Stamper {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let committed = cx.constraints().is_some();
        let read = (cx.dispatched_at(), cx.covered_epoch());
        self.stamps.lock().unwrap().push(read);
        // Marked from its last Build in the frame, so the mark waits for
        // the next one.
        if self.spin > 0 && committed {
            self.spin -= 1;
            let node = cx.node();
            cx.dirty(node, LaneBits::from_bits(1 << BUILD));
        }
        if self.asks {
            assert!(cx.hear_next(), "the list has room");
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Deadline { .. } = event else {
            return Handled::No;
        };
        let covered = if cx.covered() { "covered" } else { "shown" };
        self.log.lock().unwrap().push(format!("heard {covered}"));
        Handled::Yes
    }
}

/// Mount a [`Stamper`]; returns it with what its Builds read.
fn stamper(w: &mut Win, spin: u8, asks: bool) -> (NodeId, Stamps) {
    let stamps = Stamps::default();
    let body = Stamper {
        stamps: Arc::clone(&stamps),
        spin,
        asks,
        log: Arc::clone(&w.log),
    };
    (mount_at(w, [0.0, 0.0], NodeFlags::NONE, body), stamps)
}

fn drain(stamps: &Stamps) -> Vec<(Instant, u32)> {
    std::mem::take(&mut *stamps.lock().unwrap())
}

/// Before any dispatch a Build reads the real clock read when the window's
/// painter was made (a frame with no dispatch before it); both Builds of
/// the frame that first commits the node read that one value.
#[test]
fn a_build_before_any_dispatch_reads_the_windows_making() {
    let before = Instant::now();
    let mut w = Win::new();
    let (_, stamps) = stamper(&mut w, 0, false);
    w.frame();
    let reads = drain(&stamps);
    assert_eq!(reads.len(), 2, "built again once Measure committed it");
    assert_eq!(reads[0], reads[1], "one value a frame");
    let (made, epoch) = reads[0];
    assert!(
        before <= made && made <= w.now,
        "the clock at the painter's making, before the rig's own"
    );
    assert_eq!(epoch, w.phases.covered_epoch());
}

/// A Build reads the last dispatch's sample: a dispatch with nothing
/// pending renews it, a re-test does not, and a sampled frame's own time
/// is not it. Every Build of a frame reads one value.
#[test]
fn a_build_reads_the_last_dispatchs_clock() {
    let mut w = Win::new();
    let (node, stamps) = stamper(&mut w, 0, false);
    let at = w.now + Duration::from_millis(16);
    w.now = at;
    assert!(w.send(&[]).is_empty(), "nothing pending");
    w.frame();
    let epoch = w.phases.covered_epoch();
    assert_eq!(
        drain(&stamps),
        [(at, epoch), (at, epoch)],
        "built twice in its first frame, both from the idle dispatch"
    );

    w.phases.rehover(at + Duration::from_millis(5));
    w.phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << BUILD));
    w.frame();
    assert_eq!(drain(&stamps), [(at, epoch)], "a re-test renews nothing");

    let later = at + Duration::from_millis(33);
    w.now = later;
    w.send(&[mv(5.0, 5.0)]);
    w.phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << BUILD));
    let sampled = later + Duration::from_millis(16);
    let mut delta = FrameDelta::with_capacity(DELTA);
    w.phases.frame_sampled(false, sampled, &mut delta);
    assert_eq!(
        drain(&stamps),
        [(later, epoch)],
        "the dispatch's, not the sample's"
    );
}

/// Reading the clock marks nothing: later dispatches build nothing and
/// leave nothing owed, and the Build's read list holds no edge. A Build
/// marked again for the next frame reads the dispatch before that frame.
#[test]
fn the_clock_is_a_snapshot_with_no_mark() {
    let mut w = Win::new();
    // A Build that marks itself waits for the next frame (F-153), where a
    // strict debug build stops: that wait is what this test reads. A later
    // frame reading a later dispatch under strict writes is the test
    // above's.
    w.phases.config.strict_phase_writes = false;
    let (node, stamps) = stamper(&mut w, 1, false);
    let first = w.now + Duration::from_millis(16);
    w.now = first;
    w.send(&[]);
    w.frame();
    let epoch = w.phases.covered_epoch();
    assert_eq!(drain(&stamps), [(first, epoch), (first, epoch)]);
    assert!(w.phases.wants_frame(), "the spin marked the next frame");
    let second = first + Duration::from_millis(16);
    w.now = second;
    w.send(&[]);
    w.frame();
    assert_eq!(drain(&stamps), [(second, epoch)]);
    assert_eq!(w.phases.reads(node, BUILD).count(), 0, "no read edge");
    for k in 1..=4_u64 {
        w.now = second + Duration::from_secs(k);
        w.send(&[]);
        assert!(!w.phases.wants_frame(), "time passing owes no frame");
        w.frame();
        assert!(drain(&stamps).is_empty(), "and builds nothing");
    }
}

/// The covered epoch a Build reads is the window's at its frame; a call
/// delivered under a cover hears it covered ([`EventCx::covered`]), and
/// one delivered after the show hears it shown.
#[test]
fn a_build_reads_the_covered_epoch_and_a_handler_whether_it_is_covered() {
    let mut w = Win::new();
    let (node, stamps) = stamper(&mut w, 0, true);
    w.send(&[]);
    w.frame();
    let shown = w.phases.covered_epoch();
    assert_eq!(drain(&stamps), [(w.now, shown), (w.now, shown)]);
    w.phases.set_occluded(true);
    assert_eq!(w.send(&[]), ["heard covered"]);
    let covered = w.phases.covered_epoch();
    assert_ne!(covered, shown, "a cover counts");
    w.phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << BUILD));
    w.frame();
    assert_eq!(drain(&stamps), [(w.now, covered)], "the cover's epoch");
    w.phases.set_occluded(false);
    assert_eq!(w.send(&[]), ["heard shown"]);
}
