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
//! - A link and files that launched the app are handled before the
//!   window's first frame (`Harness::with_launch_events`, F-753); a window
//!   with no handler drops them.
//! - A parked window on the paced panel wakes for a link sent through
//!   `Harness::app_event`, presents the one frame its handler's write asks,
//!   and parks again; a compositing harness takes one the same way
//!   (`CompositeHarness::app_event`).
//!
//! The route itself (the launch buffer, its bound and caps, no handler,
//! after exit) is kui-host's `app_events` tests; the Apple Events reaching
//! it are kui-host's `tests/app_events.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kui_app::testing::{CompositeHarness, Env, Harness};
use kui_app::{AppEvent, SetupCx, Viewport};
use kui_core::cells::Local;
use kui_core::host::{Activate, HostRequest};
use kui_core::input::{Event, Handled};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx, PaintCx, Rd, StateId, lane};
use kui_frame::RefreshKind;
use kui_host::app::wake::WakeReason;
use kui_host::event::WindowEvent;
use kui_records::Paint;
use kui_types::Color;
use kui_types::files::{FileRef, Files};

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

fn files(paths: &[&str]) -> Files {
    paths.iter().copied().map(FileRef::at).collect()
}

/// What a handler logs for `event`.
fn line(who: &str, event: &AppEvent) -> String {
    match event {
        AppEvent::OpenUrl(url) => format!("{who} {url}"),
        AppEvent::OpenFiles(files) => format!("{who} files {}", files.files.len()),
        _ => format!("{who} other"),
    }
}

/// A window whose setup registers two handlers (the first counts each link
/// in the state the root paints and, for `kuiproof://activate`, asks the
/// host to bring the app forward), or none.
fn window(handlers: bool) -> (Harness, Log, StateId<Links>) {
    window_on(Env::PANEL, handlers, Vec::new())
}

/// [`window`] on `env`, opened with the `launch` events when there are any
/// (`Harness::with_launch_events`).
fn window_on(env: Env, handlers: bool, launch: Vec<AppEvent>) -> (Harness, Log, StateId<Links>) {
    let log = Log::default();
    let ids = Arc::new(Mutex::new(None));
    let setup = setup(handlers, Arc::clone(&log), Arc::clone(&ids));
    let harness = if launch.is_empty() {
        Harness::with_root(env, Config::default(), setup)
    } else {
        Harness::with_launch_events(env, Config::default(), launch, setup)
    };
    let links = ids.lock().expect("ids").expect("setup ran");
    (harness, log, links)
}

/// The window's setup ([`window`]): its state's id goes to `id_out`.
fn setup(
    handlers: bool,
    in_setup: Log,
    id_out: Arc<Mutex<Option<StateId<Links>>>>,
) -> impl FnOnce(&mut SetupCx<'_>) -> Root {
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
    }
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
    harness.send(WindowEvent::App(AppEvent::OpenFiles(files(&[
        "/a.csv", "/b.csv",
    ]))));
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

/// A link and files that launched the app wait for the window's setup, as
/// the route's launch buffer holds them, and are handled before its first
/// frame: the handlers have run, in order, once the harness has opened,
/// and the one frame it built shows their write (sent after the first
/// frame, the write would have asked a second). A window with no handler
/// drops them, as the route does: nothing runs.
#[test]
fn launch_events_are_handled_before_the_first_frame() {
    let launch = vec![
        AppEvent::OpenUrl("kuiproof://launch?n=2".to_owned()),
        AppEvent::OpenFiles(files(&["/a.csv"])),
    ];
    let (mut harness, log, links) = window_on(Env::PANEL, true, launch.clone());
    assert_eq!(
        taken(&log),
        [
            "first kuiproof://launch?n=2",
            "second kuiproof://launch?n=2",
            "first files 1",
            "second files 1"
        ]
    );
    assert_eq!(seen(&mut harness, links), 2);
    assert_eq!(harness.core().builds(), 1, "the first frame shows them");

    let (mut bare, log, links) = window_on(Env::PANEL, false, launch);
    assert!(taken(&log).is_empty());
    assert_eq!(seen(&mut bare, links), 0);
    assert_eq!(bare.core().builds(), 1);
}

/// On the paced panel (the pacer times its frames), a parked window (its
/// link stopped, nothing armed) wakes for a link sent as the runner sends
/// it (`Harness::app_event`): the send's own wake, with no refresh tick,
/// runs its handlers. It then presents the one frame their write asks, and
/// parks again.
#[test]
fn a_parked_paced_window_handles_an_app_event_with_one_frame() {
    let env = Env::PANEL.paced(RefreshKind::Adaptive, Duration::from_micros(1_500), 2);
    let (mut harness, log, links) = window_on(env, true, Vec::new());
    let _ = harness.steps(16);
    assert!(
        !harness.link_running() && harness.armed().is_none(),
        "parked"
    );
    let presents = harness.presents();
    let builds = harness.core().builds();

    harness.app_event(AppEvent::OpenUrl("kuiproof://ping?n=3".to_owned()));
    let now = harness.now();
    let reasons = harness.wake_once(now).expect("the send wakes the thread");
    assert!(reasons.contains(WakeReason::EVENT), "{reasons:?}");
    assert_eq!(
        taken(&log),
        ["first kuiproof://ping?n=3", "second kuiproof://ping?n=3"],
        "the handlers ran at the wake"
    );
    let step = harness.steps(16);
    assert_eq!(seen(&mut harness, links), 1);
    assert_eq!(harness.core().builds(), builds + 1, "{step:?}");
    assert_eq!(harness.presents(), presents + 1, "one frame presented");
    assert!(
        !harness.link_running() && harness.armed().is_none(),
        "parked again"
    );
}

/// The compositing harness (a small window drawn on the GPU) takes an app
/// event as the runner sends it, too: the handlers run at the next step
/// and the frame their write asks is composited.
#[test]
fn a_compositing_window_handles_an_app_event() {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)));
    let log = Log::default();
    let ids = Arc::new(Mutex::new(None));
    let mut harness = CompositeHarness::with_root(
        env,
        Config::default(),
        setup(true, Arc::clone(&log), Arc::clone(&ids)),
    );
    harness.steps(3);
    taken(&log);

    harness.app_event(AppEvent::OpenUrl("kuiproof://composite".to_owned()));
    let step = harness.step();
    assert_eq!(
        taken(&log),
        ["first kuiproof://composite", "second kuiproof://composite"]
    );
    assert_eq!(step.frames, 1, "the write's frame: {step:?}");
}
