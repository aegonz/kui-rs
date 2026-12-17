//! The app's active state, headless (F-1085): `WindowEvent::AppActiveChanged`
//! reaching the window's `on_app_active` handlers through the real window
//! loop, as the runner sends it from kui-host's `ActiveWatch`.
//!
//! - The window starts taking the app as active: a report of the same state
//!   runs nothing, and only a change runs the handlers, each in
//!   registration order with the new state.
//! - It keeps its order with input: a click that came before it is
//!   dispatched before its handlers run, one after it after them.
//! - A handler's write shows on the next frame; a report that changes
//!   nothing builds nothing.
//!
//! The watch's notifications are kui-host's `tests/background.rs`; the
//! runner's send on a change only, `runner.rs`'s unit test; what the
//! tooltips do with the state, kui-widgets' `tests/tip.rs` and the
//! facade's `tests/app_active.rs`.

use std::sync::{Arc, Mutex};

use kui_app::SetupCx;
use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx, PaintCx, Rd, StateId, lane};
use kui_records::Paint;
use kui_types::Color;

type Log = Arc<Mutex<Vec<String>>>;

kui_core::state! {
    /// What the first handler writes: the resigns seen.
    struct Resigns {
        seen: Local<u32>,
    }
}

/// A root that logs each press and paints a bar per resign seen, so a
/// handler's write repaints it.
struct Root {
    resigns: StateId<Resigns>,
    log: Log,
}

impl Body for Root {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let seen = *rd.local(&rd.state(self.resigns).seen);
        for n in 0..seen.min(8) {
            let left = 10.0 + 20.0 * n as f32;
            cx.fill_rect(
                [left, 10.0, left + 10.0, 40.0],
                Paint::Literal(Color::rgb(90, 200, 120)),
            );
        }
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Down { .. } = event {
            self.log.lock().expect("log").push("down".to_owned());
            return Handled::Yes;
        }
        Handled::No
    }
}

/// A window whose setup registers two handlers: the first counts each
/// resign in the state the root paints, both log the state.
fn window() -> (Harness, Log, StateId<Resigns>) {
    let log = Log::default();
    let ids = Arc::new(Mutex::new(None));
    let (in_setup, id_out) = (Arc::clone(&log), Arc::clone(&ids));
    let harness = Harness::with_root(
        Env::PANEL,
        Config::default(),
        move |cx: &mut SetupCx<'_>| {
            let resigns = cx.insert_state(|cx| Resigns { seen: cx.local(0) });
            let root = cx.root();
            cx.set_flags(root, NodeFlags::POINTER)
                .expect("the root takes the pointer");
            *id_out.lock().expect("ids") = Some(resigns);
            let (first, second) = (Arc::clone(&in_setup), Arc::clone(&in_setup));
            cx.on_app_active(move |lease, active| {
                first.lock().expect("log").push(format!("first {active}"));
                if !active {
                    lease.update(resigns, |s, marks| s.seen.edit(marks, |n| *n += 1));
                }
            });
            cx.on_app_active(move |_, active| {
                second.lock().expect("log").push(format!("second {active}"));
            });
            Root {
                resigns,
                log: in_setup,
            }
        },
    );
    let resigns = ids.lock().expect("ids").expect("setup ran");
    (harness, log, resigns)
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().expect("log"))
}

fn seen(harness: &mut Harness, resigns: StateId<Resigns>) -> u32 {
    let lease = harness.core_mut().lease();
    *lease.state(resigns).expect("the state").seen.get(&lease)
}

/// The window starts active: a report of it runs nothing. Each change runs
/// every handler in registration order with the new state, and the first's
/// write shows on the next frame; a repeated state runs and builds nothing.
#[test]
fn only_a_change_runs_the_handlers_in_order_and_a_write_shows() {
    let (mut harness, log, resigns) = window();
    let _ = harness.steps(3);
    assert!(harness.core().app_active(), "active at first");

    harness.app_active(true);
    let builds = harness.core().builds();
    let _ = harness.steps(3);
    assert_eq!(
        taken(&log),
        Vec::<String>::new(),
        "active again is no change"
    );
    assert_eq!(harness.core().builds(), builds);

    harness.app_active(false);
    let _ = harness.steps(3);
    assert_eq!(taken(&log), ["first false", "second false"]);
    assert!(!harness.core().app_active());
    assert_eq!(seen(&mut harness, resigns), 1);
    assert_eq!(harness.core().builds(), builds + 1, "the write's frame");

    harness.app_active(false);
    let _ = harness.steps(3);
    assert_eq!(taken(&log), Vec::<String>::new(), "a repeated resign");
    assert_eq!(harness.core().builds(), builds + 1, "built nothing");

    harness.app_active(true);
    let _ = harness.steps(3);
    assert_eq!(taken(&log), ["first true", "second true"]);
    assert!(harness.core().app_active());
}

/// The state keeps its order with input: a click before it is dispatched
/// before the handlers run, one after it after them.
#[test]
fn the_app_s_state_keeps_its_order_with_input() {
    let (mut harness, log, _) = window();
    let _ = harness.steps(3);

    harness.pointer_click(100.0, 100.0);
    harness.app_active(false);
    harness.step();
    assert_eq!(taken(&log), ["down", "first false", "second false"]);

    harness.app_active(true);
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(taken(&log), ["first true", "second true", "down"]);
}
