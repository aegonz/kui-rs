//! Moving the window from KUI's own title-bar area, headless: the
//! window side of `DragWindow` and `TitleBarAction`, through the real
//! window loop.
//!
//! The drag area here is a stand-in for a toolbar's empty space: it takes
//! its press, asks for a move at the press's drag start, and asks for the
//! title-bar action at a double-click. Once the system has the press, the
//! host tells the window the pointer is taken (kui-host's executor sends
//! `PointerCaptureLost` after a drag AppKit took), which the tests send
//! as the host does. They check:
//! - a press that travels past the slop asks for one move, once, with the
//!   window's host id; a press that stays within it asks for none;
//! - after the hand-over the press is over: a button-up that comes late
//!   does nothing, one that never comes leaves nothing stuck, and the next
//!   click counts as a first click;
//! - a double-click asks for the title-bar action once, and a single click
//!   asks for nothing.
//!
//! Which presses a toolbar keeps for itself (none on its buttons, open
//! menus or sheets) is the toolbar's, beside its widget.

use std::sync::{Arc, Mutex};

use kui_app::SetupCx;
use kui_app::testing::{Env, Harness};
use kui_core::input::{Button, Event, Handled};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx};
use kui_host::event::WindowEvent;
use kui_host::input::{EventTimestamp, InputEvent};
use kui_types::host::{DragWindow, HostRequest, TitleBarAction};

type Log = Arc<Mutex<Vec<String>>>;

/// The drag area: logs its pointer events, asks for a move at a primary
/// drag start and for the title-bar action at a double-click.
struct Area {
    log: Log,
}

impl Body for Area {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let line = match event {
            Event::Down { .. } => "down".to_owned(),
            Event::Up { .. } => "up".to_owned(),
            Event::Cancel => "cancel".to_owned(),
            Event::Click { count, .. } => {
                if *count == 2 {
                    cx.lease().host_send(TitleBarAction);
                }
                format!("click {count}")
            }
            Event::DragStart {
                button: Button::Primary,
                ..
            } => {
                cx.lease().host_send(DragWindow);
                "drag start".to_owned()
            }
            _ => return Handled::No,
        };
        self.log.lock().expect("log").push(line);
        Handled::Yes
    }
}

fn window() -> (Harness, Log) {
    let log = Log::default();
    let in_root = Arc::clone(&log);
    let mut harness = Harness::with_root(
        Env::PANEL,
        Config::default(),
        move |cx: &mut SetupCx<'_>| {
            let root = cx.root();
            cx.set_flags(root, NodeFlags::POINTER)
                .expect("the root takes the pointer");
            Area { log: in_root }
        },
    );
    let _ = harness.steps(3);
    (harness, log)
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().expect("log"))
}

/// The requests the window handed its host, by kind, each with its window
/// id set.
fn asked(harness: &Harness) -> Vec<&'static str> {
    harness
        .take_host_jobs()
        .into_iter()
        .map(|job| {
            assert!(job.window.is_some(), "a window's request names its window");
            match job.request {
                HostRequest::DragWindow(_) => "drag window",
                HostRequest::TitleBarAction(_) => "title bar action",
                _ => "other",
            }
        })
        .collect()
}

/// What the host sends once AppKit has the press.
fn pointer_taken(harness: &Harness) {
    let now = harness.now();
    harness.send(WindowEvent::Input(InputEvent::PointerCaptureLost {
        timestamp: EventTimestamp::new(now, now, 0),
    }));
}

/// Press at (100, 100) and move `by` points to the right, one point a move.
fn press_and_move(harness: &Harness, by: u8) {
    harness.pointer_move(100.0, 100.0);
    harness.pointer_button(true, 100.0, 100.0);
    for x in 1..=by {
        harness.pointer_move(100.0 + f32::from(x), 100.0);
    }
}

/// A press that travels past the slop asks for one move, once; one that
/// stays within it asks for none.
#[test]
fn a_drag_past_the_slop_asks_once_for_a_move() {
    let (mut harness, log) = window();

    press_and_move(&harness, 3);
    harness.step();
    assert_eq!(taken(&log), ["down"]);
    assert!(asked(&harness).is_empty(), "within the slop: no move");

    for x in 4..=12_u8 {
        harness.pointer_move(100.0 + f32::from(x), 100.0);
    }
    harness.step();
    assert_eq!(taken(&log), ["drag start"]);
    assert_eq!(asked(&harness), ["drag window"]);

    harness.pointer_move(130.0, 100.0);
    harness.step();
    assert!(asked(&harness).is_empty(), "one move a press");
    pointer_taken(&harness);
    harness.step();
    assert_eq!(taken(&log), ["cancel"]);
}

/// After the hand-over the press is over: a late button-up does nothing,
/// a button-up that never comes leaves nothing stuck, and the next click,
/// on the same spot right after a click, counts as a first click.
#[test]
fn after_the_hand_over_the_press_is_over() {
    for late_up in [true, false] {
        let (mut harness, log) = window();
        harness.pointer_click(100.0, 100.0);
        harness.step();
        assert_eq!(taken(&log), ["down", "up", "click 1"]);

        press_and_move(&harness, 6);
        harness.step();
        assert_eq!(taken(&log), ["down", "drag start"]);
        assert_eq!(asked(&harness), ["drag window"]);
        pointer_taken(&harness);
        if late_up {
            harness.pointer_button(false, 106.0, 100.0);
        }
        harness.step();
        assert_eq!(taken(&log), ["cancel"], "late up {late_up}: nothing after");

        harness.pointer_click(100.0, 100.0);
        harness.step();
        assert_eq!(
            taken(&log),
            ["down", "up", "click 1"],
            "late up {late_up}: a first click"
        );
        assert!(asked(&harness).is_empty(), "late up {late_up}");
    }
}

/// A double-click asks for the title-bar action once; a single click asks
/// for nothing.
#[test]
fn a_double_click_asks_for_the_title_bar_action() {
    let (mut harness, log) = window();
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert!(asked(&harness).is_empty(), "a single click");
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(
        taken(&log),
        ["down", "up", "click 1", "down", "up", "click 2"]
    );
    assert_eq!(asked(&harness), ["title bar action"]);
}
