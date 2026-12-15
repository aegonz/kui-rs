//! The OS input settings' window side, headless (F-928):
//! `WindowEvent::InputPreferencesChanged` reaching the core through the real
//! window loop, as the runner sends it after the first press once the
//! window becomes key.
//!
//! - A press reads the scroll-track setting the last event gave
//!   (`EventCx::scroll_track_jumps`); a window pages until told otherwise.
//! - The setting keeps its order with input: a click that came before it
//!   reads the old setting, though input otherwise waits for the frame's
//!   produce point; one that came after it reads the new one.
//! - A setting alone builds no frame, and one that changes nothing does
//!   nothing.
//!
//! Reading the setting from the OS and when (the open, the first press at
//! each key gain) is the runner's (`input_read`, `sync_input_preferences`) and
//! kui-host's (`InputPreferences::read`); the read at the open and the
//! key's meaning on a real Mac are an owner-attended check. The arm's
//! frame for input that came before a change is not asserted here: that
//! input asks for its own frame either way.

use std::sync::{Arc, Mutex};

use kui_app::SetupCx;
use kui_app::testing::{Env, Harness};
use kui_core::input::{Event, Handled};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx};
use kui_host::window::InputPreferences;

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
};
const PAGES: InputPreferences = InputPreferences {
    scroll_track_jumps: false,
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
