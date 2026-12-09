//! The app event route's window side, headless (host-seam note §3.4,
//! §4 (d), B4): `WindowEvent::App` reaching the owner window's
//! `on_app_event` handlers through the real window loop.
//!
//! - The handlers run in registration order, each with the event, on the
//!   UI thread; a write one makes shows on the next frame; a window whose
//!   setup registered none says so (`takes_app_events`) and runs nothing.
//! - An app event keeps its order with input: a click that came before it
//!   is dispatched before its handlers run, one after it after them.
//! - A covered owner handles an app event with no frame: its handler's
//!   write is applied and the request it starts reaches the host, and the
//!   frame that shows them comes when the window uncovers.
//!
//! The route itself (the launch buffer, its bound and caps, no handler,
//! after exit) is kui-host's `app_events` tests; the Apple Events reaching
//! it are kui-host's `tests/app_events.rs`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kui_app::testing::{Env, Harness};
use kui_app::{AppEvent, SetupCx};
use kui_core::cells::Local;
use kui_core::host::{Activate, HostRequest};
use kui_core::input::{Event, Handled};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx, PaintCx, Rd, StateId, lane};
use kui_host::event::WindowEvent;
use kui_records::Paint;
use kui_types::Color;

type Log = Arc<Mutex<Vec<String>>>;

kui_core::state! {
    /// What the handlers write: the links seen.
    struct Links {
        seen: Local<u32>,
    }
}

/// A root that logs each press and paints a bar per link seen, so a
/// handler's write repaints it.
struct Root {
    links: StateId<Links>,
    log: Log,
}

impl Body for Root {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let seen = *rd.local(&rd.state(self.links).seen);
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

/// What a handler logs for `event`.
fn line(who: &str, event: &AppEvent) -> String {
    match event {
        AppEvent::OpenUrl(url) => format!("{who} {url}"),
        AppEvent::OpenFiles(paths) => format!("{who} files {}", paths.len()),
        _ => format!("{who} other"),
    }
}

/// A window whose setup registers two handlers (the first counts each link
/// in the state the root paints and, for `kuiproof://activate`, asks the
/// host to bring the app forward), or none.
fn window(handlers: bool) -> (Harness, Log, StateId<Links>) {
    let log = Log::default();
    let in_setup = Arc::clone(&log);
    let ids = Arc::new(Mutex::new(None));
    let id_out = Arc::clone(&ids);
    let harness = Harness::with_root(
        Env::PANEL,
        Config::default(),
        move |cx: &mut SetupCx<'_>| {
            let links = cx.insert_state(|cx| Links { seen: cx.local(0) });
            let root = cx.root();
            cx.set_flags(root, NodeFlags::POINTER)
                .expect("the root takes the pointer");
            *id_out.lock().expect("ids") = Some(links);
            if handlers {
                let first = Arc::clone(&in_setup);
                let second = Arc::clone(&in_setup);
                cx.on_app_event(move |cx, event| {
                    first.lock().expect("log").push(line("first", event));
                    cx.update(links, |s, marks| s.seen.edit(marks, |n| *n += 1));
                    if *event == AppEvent::OpenUrl("kuiproof://activate".to_owned()) {
                        cx.host_send(Activate);
                    }
                });
                cx.on_app_event(move |_, event| {
                    second.lock().expect("log").push(line("second", event));
                });
            }
            Root {
                links,
                log: in_setup,
            }
        },
    );
    let links = ids.lock().expect("ids").expect("setup ran");
    (harness, log, links)
}

fn url(text: &str) -> WindowEvent {
    WindowEvent::App(AppEvent::OpenUrl(text.to_owned()))
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().expect("log"))
}

fn seen(harness: &mut Harness, links: StateId<Links>) -> u32 {
    let lease = harness.core_mut().lease();
    *lease.state(links).expect("the state").seen.get(&lease)
}

/// Every handler runs, in registration order, with the event; the first's
/// write shows on the next frame. A window with no handler says so, and an
/// app event sent to it runs nothing and builds nothing.
#[test]
fn handlers_run_in_order_and_a_write_shows_on_the_next_frame() {
    let (mut harness, log, links) = window(true);
    assert!(harness.core().takes_app_events());
    let _ = harness.steps(3);
    taken(&log);

    harness.send(url("kuiproof://ping?n=1"));
    harness.send(WindowEvent::App(AppEvent::OpenFiles(vec![
        PathBuf::from("/a.csv"),
        PathBuf::from("/b.csv"),
    ])));
    let step = harness.step();
    assert_eq!(
        taken(&log),
        [
            "first kuiproof://ping?n=1",
            "second kuiproof://ping?n=1",
            "first files 2",
            "second files 2"
        ]
    );
    assert_eq!(seen(&mut harness, links), 2);
    assert_eq!(
        step.builds, 1,
        "the write shows on the next frame: {step:?}"
    );
    assert_eq!(harness.steps(4).builds, 0, "then idle");

    let (mut bare, log, links) = window(false);
    assert!(!bare.core().takes_app_events());
    let _ = bare.steps(3);
    bare.send(url("kuiproof://ping?n=2"));
    let step = bare.steps(3);
    assert!(taken(&log).is_empty());
    assert_eq!(seen(&mut bare, links), 0);
    assert_eq!(step.builds, 0, "nothing ran: {step:?}");
}

/// A click that came before the link is dispatched before the link's
/// handlers run, though input otherwise waits for the frame's produce
/// point; one that came after it, after them.
#[test]
fn an_app_event_keeps_its_order_with_input() {
    let (mut harness, log, _) = window(true);
    let _ = harness.steps(3);
    taken(&log);

    harness.pointer_click(100.0, 100.0);
    harness.send(url("kuiproof://after-click"));
    harness.step();
    assert_eq!(
        taken(&log),
        [
            "down",
            "first kuiproof://after-click",
            "second kuiproof://after-click"
        ]
    );

    harness.send(url("kuiproof://before-click"));
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(
        taken(&log),
        [
            "first kuiproof://before-click",
            "second kuiproof://before-click",
            "down"
        ]
    );
}

/// A covered owner (a browser over it, say) handles a link at once with no
/// frame: its handler's write is applied and the request it starts reaches
/// the host; the frame that shows them comes when the window uncovers.
#[test]
fn a_covered_owner_handles_an_app_event_with_no_frame() {
    let (mut harness, log, links) = window(true);
    let _ = harness.steps(3);
    taken(&log);
    harness.send(WindowEvent::Occluded { occluded: true });
    let now = harness.now();
    harness.run_until(now);
    let (builds, presents) = (harness.core().builds(), harness.presents());

    harness.send(url("kuiproof://activate"));
    let now = harness.now();
    harness.run_until(now);
    assert_eq!(
        taken(&log),
        ["first kuiproof://activate", "second kuiproof://activate"]
    );
    assert_eq!(seen(&mut harness, links), 1, "the write is applied");
    harness.host().with_jobs(|jobs| {
        assert_eq!(jobs.len(), 1, "the handler's request left");
        assert_eq!(jobs[0].request, HostRequest::Activate(Activate));
    });
    assert_eq!(harness.core().builds(), builds, "with no frame");
    assert_eq!(harness.presents(), presents);

    harness.send(WindowEvent::Occluded { occluded: false });
    let shown = harness.steps(2);
    assert!(shown.builds >= 1, "the uncover's frame shows it: {shown:?}");
}
