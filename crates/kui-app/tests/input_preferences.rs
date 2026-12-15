//! The OS input settings' window side, headless (F-928, B-pop2, F-978):
//! `WindowEvent::InputPreferencesChanged` reaching the core through the real
//! window loop, as the runner sends it when the track-click choice's
//! observer reports a change, and after a Tab.
//!
//! - A press reads the scroll-track setting the last event gave
//!   (`EventCx::scroll_track_jumps`); a window pages until told otherwise.
//! - The setting keeps its order with input: a click that came before it
//!   reads the old setting, though input otherwise waits for the frame's
//!   produce point; one that came after it reads the new one.
//! - A setting alone builds no frame, and one that changes nothing does
//!   nothing.
//! - Full Keyboard Access is on until told otherwise, and follows the
//!   setting alone too.
//!
//! Reading the settings from the OS and when (the open; the track-click
//! choice's observer; each Tab for Full Keyboard Access) is the runner's
//! (`reads_keyboard_access`, `with_scroll_track_jumps`,
//! `sync_input_preferences`) and kui-host's (`InputPreferences::read`,
//! `ScrollTrackJumpsObserver`); the read at the open, the observer on the
//! real setting and the key's meaning on a real Mac are an owner-attended
//! check. The arm's
//! frame for input that came before a change is not asserted here: that
//! input asks for its own frame either way.

use std::sync::{Arc, Mutex};

use kui_app::SetupCx;
use kui_app::testing::{Env, Harness, Modifiers, NamedKey};
use kui_core::input::{Event, Handled};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{Body, Config, EventCx, MeasureCx, Rd, lane};
use kui_core::slots::At;
use kui_host::window::InputPreferences;
use kui_types::Size;

type Log = Arc<Mutex<Vec<String>>>;

/// A root that logs what each press reads of the setting.
struct Root {
    log: Log,
}

impl Body for Root {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Down { .. } = event {
            let line = format!("down jumps={}", cx.scroll_track_jumps());
            self.log.lock().expect("log").push(line);
            return Handled::Yes;
        }
        Handled::No
    }
}

fn window() -> (Harness, Log) {
    let log = Log::default();
    let in_root = Arc::clone(&log);
    let harness = Harness::with_root(
        Env::PANEL,
        Config::default(),
        move |cx: &mut SetupCx<'_>| {
            let root = cx.root();
            cx.set_flags(root, NodeFlags::POINTER)
                .expect("the root takes the pointer");
            Root { log: in_root }
        },
    );
    (harness, log)
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().expect("log"))
}

const JUMPS: InputPreferences = InputPreferences {
    scroll_track_jumps: true,
    full_keyboard_access: true,
};
const PAGES: InputPreferences = InputPreferences {
    scroll_track_jumps: false,
    full_keyboard_access: true,
};
const NO_FKA: InputPreferences = InputPreferences {
    scroll_track_jumps: false,
    full_keyboard_access: false,
};

/// A press reads the setting the last event gave, in order with input: the
/// click before the change reads the old one, the click after it the new.
#[test]
fn a_press_reads_the_setting_in_order_with_input() {
    let (mut harness, log) = window();
    let _ = harness.steps(3);

    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(taken(&log), ["down jumps=false"], "pages until told");

    harness.pointer_click(100.0, 100.0);
    harness.input_preferences(JUMPS);
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(
        taken(&log),
        ["down jumps=false", "down jumps=true"],
        "the click before the change reads the old setting"
    );

    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(taken(&log), ["down jumps=true"], "it stays");

    harness.input_preferences(PAGES);
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(taken(&log), ["down jumps=false"]);
}

/// A setting alone builds no frame, changed or not; nothing waits after it.
#[test]
fn a_setting_alone_builds_no_frame() {
    let (mut harness, log) = window();
    let _ = harness.steps(3);
    assert_eq!(harness.steps(3).builds, 0, "idle");

    harness.input_preferences(JUMPS);
    assert_eq!(harness.steps(3).builds, 0, "a change: no frame");
    harness.input_preferences(JUMPS);
    assert_eq!(harness.steps(3).builds, 0, "the same again: nothing");

    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(taken(&log), ["down jumps=true"], "the change was applied");
}

/// Full Keyboard Access: on until told otherwise (a window starts as the
/// harness does), off and on again by the setting alone, with no frame.
#[test]
fn full_keyboard_access_follows_the_setting() {
    let (mut harness, _log) = window();
    let _ = harness.steps(3);
    assert!(
        harness.core().phases().full_keyboard_access(),
        "on until told"
    );
    assert_eq!(InputPreferences::default(), PAGES, "the start");

    harness.input_preferences(NO_FKA);
    assert_eq!(harness.steps(3).builds, 0, "no frame");
    assert!(!harness.core().phases().full_keyboard_access());
    assert!(!harness.core().phases().scroll_track_jumps());

    harness.input_preferences(PAGES);
    let _ = harness.steps(1);
    assert!(harness.core().phases().full_keyboard_access());
}

/// A Tab stop with room: Tab passes over a node laid out with no area.
struct Stop;

impl Body for Stop {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 20.0)
    }
}

/// Full Keyboard Access keeps its order with the Tabs around it: over a
/// field, two controls and a field, a Tab before the change reaches the
/// first control, and one after it passes the second control to the last
/// field, all in one step. A change never applied would stop at the second
/// control.
#[test]
fn full_keyboard_access_keeps_its_order_with_the_tabs() {
    let (mut harness, _log) = window();
    let root = harness.root();
    let stop = |extra: NodeFlags| MountSpec {
        flags: NodeFlags::FOCUSABLE | NodeFlags::KEYS | extra,
        ..MountSpec::new(NodeKind::new(1))
    };
    let [first, control, second_control, last]: [NodeId; 4] = harness.edit(|lease| {
        [
            NodeFlags::NONE,
            NodeFlags::TAB_CONTROL,
            NodeFlags::TAB_CONTROL,
            NodeFlags::NONE,
        ]
        .map(|extra| {
            lease
                .mount(Some(root), At::End, stop(extra), Stop)
                .expect("mounted")
        })
    });
    let _ = harness.steps(3);
    harness.edit(|lease| lease.focus(Some(first)));
    let _ = harness.steps(1);
    assert_eq!(harness.core().phases().focused(), Some(first));

    harness.key_named(NamedKey::Tab, Modifiers::default());
    harness.input_preferences(NO_FKA);
    harness.key_named(NamedKey::Tab, Modifiers::default());
    harness.step();
    assert_eq!(
        harness.core().phases().focused(),
        Some(last),
        "the first Tab reached the control {control:?}, the second passed \
         {second_control:?}"
    );
}
