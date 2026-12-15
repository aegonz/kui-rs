//! The open and save panels, headless (host-seam note §4 (e)): a view's
//! `HostCall` for a panel in a harness window whose requests go to the
//! fake host.
//!
//! - A panel request round-trips: the fake holds it as the panel it is, and
//!   the picks settle the remote; the user's Cancel is an answer, an empty
//!   one.
//! - The running fake answers each panel from its script (`ScriptedPanels`):
//!   the next pick, or a Cancel.
//! - A panel's cancel reaches the host at once (it can close the panel
//!   showing), where an open URL's waits, inert, for the next request.
//! - `try_start` refuses while a panel is up (one sheet per window); a
//!   second call's panel on the same window reaches the host and fails
//!   `Busy`, as on the system host.
//! - A type the test makes the scripted panels refuse fails `Invalid`, as
//!   the system host answers a compound extension or an undeclared
//!   identifier.
//! - Idle: no frame and no main wake while a panel shows, none after its
//!   answer, and steady frames after the answer allocate nothing.
//!
//! The live-sheet table (a sheet's answer, `Busy`, `Lost` at a close even
//! when the completion runs after it, the free-standing panel from a
//! handle) is the process executor's: kui-host's `services/panels.rs`
//! tests it with held stand-in panels.

use std::path::PathBuf;

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::host::{
    Executor, HostCall, HostError, HostRefused, HostReply, HostRequest, OpenPanel, OpenUrl,
    SavePanel, Ticket,
};
use kui_core::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::lane::Paint;
use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked};
use kui_core::remote::{Failure, Remote, ReqId};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_host::app::host_seam::Seen;
use kui_records::KindId;
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

type Picked = Remote<Vec<PathBuf>, HostError>;
type Saved = Remote<Option<PathBuf>, HostError>;

kui_core::state! {
    /// An import's and an export's state: the remotes the view reads and
    /// the calls that show the panels.
    struct Files {
        picked: Local<Picked>,
        open: Untracked<HostCall<Vec<PathBuf>>>,
        saved: Local<Saved>,
        save: Untracked<HostCall<Option<PathBuf>>>,
        link: Local<Remote<(), HostError>>,
        url: Untracked<HostCall<()>>,
        /// A tick the view also reads: steady frames.
        tick: Local<u64>,
    }
}

/// The view: a square whose colour follows the picks, its Paints counted.
struct FilesView {
    st: StateId<Files>,
    paints: u64,
}

impl Body for FilesView {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let files = rd.state(self.st);
        let shade = match rd.local(&files.picked) {
            Remote::Idle => 0,
            Remote::Pending { .. } => 1,
            Remote::Ready { value, .. } => 2 + u8::try_from(value.len()).unwrap_or(0),
            Remote::Failed { .. } => 99,
        };
        let tick = u8::try_from(*rd.local(&files.tick) % 200).unwrap_or(0);
        cx.fill_rect(
            [0.0, 0.0, 10.0, 10.0],
            kui_records::Paint::Literal(Color::rgb(shade, tick, 0)),
        );
    }
}

struct Window {
    h: Harness,
    st: StateId<Files>,
    view: NodeId,
}

impl Window {
    fn new() -> Self {
        let mut h = Harness::new(Env::PANEL, ());
        let root = h.root();
        let (st, view) = h.edit(|lease| {
            let (open, open_replies) = lease.host_call::<Vec<PathBuf>>();
            let (save, save_replies) = lease.host_call::<Option<PathBuf>>();
            let (url, url_replies) = lease.host_call::<()>();
            let st = lease.insert_state(|cx| Files {
                picked: cx.local(Remote::Idle),
                open: Untracked::new(open),
                saved: cx.local(Remote::Idle),
                save: Untracked::new(save),
                link: cx.local(Remote::Idle),
                url: Untracked::new(url),
                tick: cx.local(0),
            });
            lease.own_inbox(open_replies, st, |s: &mut Files, marks, reply| {
                reply.apply(&mut s.picked, marks);
            });
            lease.own_inbox(save_replies, st, |s: &mut Files, marks, reply| {
                reply.apply(&mut s.saved, marks);
            });
            lease.own_inbox(url_replies, st, |s: &mut Files, marks, reply| {
                reply.apply(&mut s.link, marks);
            });
            let spec = MountSpec {
                reserve: RecordReserve::NONE.records(KindId::Quad, 1),
                ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default())
            };
            let view = lease
                .mount(Some(root), At::End, spec, FilesView { st, paints: 0 })
                .expect("a mount");
            (st, view)
        });
        h.steps(16);
        Self { h, st, view }
    }

    fn open(&mut self, panel: OpenPanel) -> Result<ReqId, HostRefused> {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.open.get_mut().try_start(&mut s.picked, marks, panel)
                })
            })
            .expect("the state")
    }

    fn save(&mut self, panel: SavePanel) -> Result<ReqId, HostRefused> {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.save.get_mut().try_start(&mut s.saved, marks, panel)
                })
            })
            .expect("the state")
    }

    fn cancel_open(&mut self) -> Option<ReqId> {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| s.open.get_mut().cancel(&mut s.picked, marks))
            })
            .expect("the state")
    }

    fn open_url(&mut self, url: &str) {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.url.get_mut().start(&mut s.link, marks, OpenUrl::web(url))
                })
            })
            .expect("the state")
            .expect("started");
    }

    fn cancel_url(&mut self) {
        let st = self.st;
        self.h
            .edit(|lease| lease.update(st, |s, marks| s.url.get_mut().cancel(&mut s.link, marks)))
            .expect("the state")
            .expect("pending");
    }

    fn picked(&mut self) -> Picked {
        let st = self.st;
        let lease = self.h.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .picked
            .get(&lease)
            .clone()
    }

    fn saved(&mut self) -> Saved {
        let st = self.st;
        let lease = self.h.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .saved
            .get(&lease)
            .clone()
    }

    fn paints(&self) -> u64 {
        self.h
            .body::<FilesView>(self.view)
            .expect("the view")
            .paints
    }

    /// The one request the fake host holds: its ticket.
    fn held(&self) -> Ticket {
        let tickets = self.h.host().tickets();
        assert_eq!(tickets.len(), 1, "{tickets:?}");
        tickets[0]
    }
}

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

/// An open panel round-trips: the fake host holds the panel request as
/// asked, and the picks settle the remote on the next frame; a save
/// panel's pick, then the user's Cancel, an empty answer.
#[test]
fn a_panel_round_trips_and_a_cancel_answers_empty() {
    let mut w = Window::new();
    let asked = OpenPanel::files().multiple().of_types(["csv"]);
    assert_eq!(w.open(asked.clone()), Ok(ReqId::new(1)));
    w.h.step();
    let ticket = w.held();
    w.h.host().with_jobs(|jobs| {
        assert_eq!(jobs[0].request, HostRequest::OpenPanel(asked));
        assert_eq!(jobs[0].executor(), Executor::Main);
    });
    let picked = paths(&["/tmp/a.csv", "/tmp/b.csv"]);
    assert!(w.h.host().answer(ticket, HostReply::Paths(picked.clone())));
    let paints = w.paints();
    w.h.step();
    assert_eq!(
        w.picked(),
        Remote::Ready {
            req: ReqId::new(1),
            value: picked
        }
    );
    assert_eq!(w.paints(), paints + 1, "the picks repainted the view");
    w.save(SavePanel::new().named("report.csv")).unwrap();
    w.h.step();
    let save = w.held();
    assert!(
        w.h.host()
            .answer(save, HostReply::Path(Some("/tmp/r.csv".into())))
    );
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Ready {
            req: ReqId::new(1),
            value: Some(PathBuf::from("/tmp/r.csv"))
        }
    );
    w.save(SavePanel::new()).unwrap();
    w.h.step();
    let cancelled = w.held();
    assert!(w.h.host().answer(cancelled, HostReply::Path(None)));
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Ready {
            req: ReqId::new(2),
            value: None
        },
        "the user's Cancel is an answer"
    );
}

/// The running fake answers each panel from its script, in order: the next
/// pick, or a Cancel; with nothing scripted, a Cancel.
#[test]
fn the_running_fake_answers_panels_from_its_script() {
    let mut w = Window::new();
    w.h.host().run_in_order(true);
    w.h.host().panels().pick(["/tmp/a.csv"]);
    w.h.host().panels().cancel();
    w.open(OpenPanel::files()).unwrap();
    w.h.step();
    w.h.step();
    assert_eq!(
        w.picked(),
        Remote::Ready {
            req: ReqId::new(1),
            value: paths(&["/tmp/a.csv"])
        }
    );
    w.open(OpenPanel::files()).unwrap();
    w.h.step();
    w.h.step();
    assert_eq!(
        w.picked(),
        Remote::Ready {
            req: ReqId::new(2),
            value: Vec::new()
        },
        "the scripted Cancel"
    );
    w.save(SavePanel::new()).unwrap();
    w.h.step();
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Ready {
            req: ReqId::new(1),
            value: None
        },
        "nothing scripted: a Cancel"
    );
    assert_eq!(w.h.host().panels().left(), 0);
    assert!(w.h.host().tickets().is_empty(), "nothing held");
}

/// One panel per window: `try_start` refuses while one is up, and the
/// refusal changes nothing.
#[test]
fn try_start_refuses_while_a_panel_is_up() {
    let mut w = Window::new();
    w.open(OpenPanel::files()).unwrap();
    assert_eq!(w.open(OpenPanel::folders()), Err(HostRefused::Busy));
    w.h.step();
    let ticket = w.held();
    assert!(w.h.host().answer(ticket, HostReply::Paths(Vec::new())));
    w.h.step();
    assert_eq!(w.open(OpenPanel::folders()), Ok(ReqId::new(2)));
}

/// An import sheet up and an export from another call on the same window:
/// the call's own `try_start` cannot see the other call, so the request
/// reaches the host, which answers it `Busy` (one sheet per window), as the
/// system host does; the import is untouched and answers as before.
#[test]
fn a_second_call_s_panel_on_one_window_fails_busy() {
    let mut w = Window::new();
    w.open(OpenPanel::files()).unwrap();
    w.h.step();
    let import = w.held();
    assert_eq!(w.save(SavePanel::new()), Ok(ReqId::new(1)));
    w.h.step();
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::App(HostError::Busy),
            last: None,
        }
    );
    assert_eq!(w.held(), import, "the import is still the one held");
    assert!(
        w.h.host()
            .answer(import, HostReply::Paths(paths(&["/tmp/a.csv"])))
    );
    w.h.step();
    assert_eq!(
        w.picked(),
        Remote::Ready {
            req: ReqId::new(1),
            value: paths(&["/tmp/a.csv"])
        }
    );
    assert_eq!(w.save(SavePanel::new()), Ok(ReqId::new(2)), "free again");
    w.h.step();
    assert_eq!(w.h.host().tickets().len(), 1, "the export is held");
}

/// A panel for a type the system host cannot make (a compound extension,
/// an undeclared identifier) fails `Invalid` once the test tells the
/// scripted panels so, and is never held: the headless side of a bare
/// binary's `of_types(["com.example.layout"])`.
#[test]
fn a_refused_type_fails_invalid() {
    let mut w = Window::new();
    w.h.host().panels().refuse_type("com.example.layout");
    w.save(SavePanel::new().of_types(["com.example.layout"]))
        .unwrap();
    w.h.step();
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::App(HostError::Invalid("a type names no file type")),
            last: None,
        }
    );
    assert!(w.h.host().tickets().is_empty(), "never held");
}

/// A panel's cancel reaches the host at once: the panel showing can be
/// closed, so the cancel owes the main executor its wake, and the host
/// takes the panel out unanswered. An open URL's cancel, for work the
/// host already took, owes none.
#[test]
fn a_panels_cancel_reaches_the_host_at_once() {
    let mut w = Window::new();
    w.open_url("https://a.example");
    w.h.step();
    let url = w.held();
    let wakes = w.h.host().main_wakes();
    w.cancel_url();
    w.h.step();
    assert_eq!(w.h.host().main_wakes(), wakes, "an open URL's cancel waits");
    assert_eq!(w.h.host().tickets(), [url], "not seen yet");
    assert!(w.h.host().fail(url, HostError::NoHandler));
    w.open(OpenPanel::files()).unwrap();
    w.h.step();
    let panel = w.held();
    let wakes = w.h.host().main_wakes();
    assert_eq!(w.cancel_open(), Some(ReqId::new(1)));
    w.h.step();
    assert_eq!(
        w.h.host().main_wakes(),
        wakes + 1,
        "the panel's cancel woke the executor"
    );
    assert!(w.h.host().seen().contains(&Seen::Cancel {
        ticket: panel,
        held: true
    }));
    assert!(w.h.host().tickets().is_empty(), "the panel was taken out");
    assert_eq!(w.picked(), Remote::Idle, "the value shown, kept");
}

/// While a panel shows and after its answer, an idle window runs no frame
/// and wakes no main thread; steady frames (a tick the view reads), with
/// the panel up and after its answer, allocate nothing.
#[test]
fn an_idle_window_with_a_panel_up_does_nothing() {
    let mut w = Window::new();
    w.open(OpenPanel::files()).unwrap();
    w.h.step();
    let ticket = w.held();
    let wakes = w.h.host().main_wakes();
    assert_eq!(wakes, 1, "the request's one wake");
    assert_eq!(w.h.steps(8).frames, 0, "no frame while the panel shows");
    assert_eq!(w.h.host().main_wakes(), wakes);
    let st = w.st;
    let mut n = 0_u64;
    w.h.assert_no_allocs(120, |h| {
        n += 1;
        h.edit(|lease| lease.update(st, |s, marks| s.tick.set(marks, n)));
    });
    assert!(w.picked().is_pending(), "the panel was still up");
    assert_eq!(w.h.steps(8).frames, 0, "idle with it up");
    assert_eq!(w.h.host().main_wakes(), wakes, "and no wake");
    assert!(
        w.h.host()
            .answer(ticket, HostReply::Paths(paths(&["/tmp/a"])))
    );
    w.h.step();
    assert_eq!(w.h.steps(8).frames, 0, "idle after the answer");
    assert_eq!(w.h.host().main_wakes(), wakes, "none after it");
    w.h.assert_no_allocs(120, |h| {
        n += 1;
        h.edit(|lease| lease.update(st, |s, marks| s.tick.set(marks, n)));
    });
    assert_eq!(w.h.steps(8).frames, 0, "idle again");
}
