//! The open and save panels, headless (host-seam note §4 (e)): a view's
//! `HostCall` for a panel in a harness window whose requests go to the
//! fake host.
//!
//! - A panel request round-trips: the fake holds it as the panel it is, and
//!   the picks settle the remote; the user's Cancel is an answer of its own.
//! - One function of the app takes in the files of a panel and those opened
//!   from the Finder.
//! - The running fake answers each panel from its script (`ScriptedPanels`):
//!   the next pick, or a Cancel.
//! - A panel's cancel reaches the host at once (it can close the panel
//!   showing), where an open URL's waits, inert, for the next request.
//! - `try_start` refuses while a panel is up (one sheet per window); a
//!   second call's panel on the same window reaches the host and fails
//!   `Busy`, as on the system host.
//! - A panel that its own check refuses fails `Invalid`, as on the system
//!   host.
//! - Idle: no frame and no main wake while a panel shows, none after its
//!   answer, and steady frames after the answer allocate nothing.
//!
//! The live-sheet table (a sheet's answer, `Busy`, `Lost` at a close even
//! when the completion runs after it, the free-standing panel from a
//! handle) is the process executor's: kui-host's `services/panels.rs`
//! tests it with held stand-in panels.

use std::cell::Cell;

use kui_app::AppEvent;
use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::host::{
    Executor, HostCall, HostError, HostRefused, HostReply, HostRequest, OpenPanel, OpenUrl,
    SavePanel, Ticket,
};
use kui_core::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::lane::Paint;
use kui_core::phase::{Body, Config, Marks, PaintCx, Rd, StateId, Untracked};
use kui_core::remote::{Failure, Remote, ReqId};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_host::app::host_seam::Seen;
use kui_host::event::WindowEvent;
use kui_records::KindId;
use kui_types::Color;
use kui_types::files::{FileRef, FileType, Files, Opened, Saved};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

type Picked = Remote<Opened, HostError>;
type Exported = Remote<Saved, HostError>;

kui_core::state! {
    /// An import's and an export's state: the remotes the view reads and
    /// the calls that show the panels.
    struct Import {
        picked: Local<Picked>,
        open: Untracked<HostCall<Opened>>,
        saved: Local<Exported>,
        save: Untracked<HostCall<Saved>>,
        /// What came in, from a panel or from the Finder.
        taken: Local<Vec<Files>>,
        link: Local<Remote<(), HostError>>,
        url: Untracked<HostCall<()>>,
        /// A tick the view also reads: steady frames.
        tick: Local<u64>,
    }
}

/// The view: a square whose colour follows the picks, its Paints counted.
struct FilesView {
    st: StateId<Import>,
    paints: u64,
}

impl Body for FilesView {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let files = rd.state(self.st);
        let shade = match rd.local(&files.picked) {
            Remote::Idle => 0,
            Remote::Pending { .. } => 1,
            Remote::Ready { value, .. } => match value {
                Opened::Files(files) => 3 + u8::try_from(files.files.len()).unwrap_or(0),
                Opened::Cancelled => 2,
            },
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
    st: StateId<Import>,
    view: NodeId,
}

impl Window {
    fn new() -> Self {
        let mut h = Harness::new(Env::PANEL, ());
        let root = h.root();
        let (st, view) = h.edit(|lease| {
            let (open, open_replies) = lease.host_call::<Opened>();
            let (save, save_replies) = lease.host_call::<Saved>();
            let (url, url_replies) = lease.host_call::<()>();
            let st = lease.insert_state(|cx| Import {
                picked: cx.local(Remote::Idle),
                open: Untracked::new(open),
                saved: cx.local(Remote::Idle),
                save: Untracked::new(save),
                taken: cx.local(Vec::new()),
                link: cx.local(Remote::Idle),
                url: Untracked::new(url),
                tick: cx.local(0),
            });
            lease.own_inbox(open_replies, st, |s: &mut Import, marks, reply| {
                reply.apply(&mut s.picked, marks);
            });
            lease.own_inbox(save_replies, st, |s: &mut Import, marks, reply| {
                reply.apply(&mut s.saved, marks);
            });
            lease.own_inbox(url_replies, st, |s: &mut Import, marks, reply| {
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

    fn saved(&mut self) -> Exported {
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

fn files(paths: &[&str]) -> Files {
    paths.iter().copied().map(FileRef::at).collect()
}

fn opened(paths: &[&str]) -> Opened {
    Opened::Files(files(paths))
}

/// An open panel round-trips: the fake host holds the panel request as
/// asked, and the picks settle the remote on the next frame; a save
/// panel's pick, then the user's Cancel.
#[test]
fn a_panel_round_trips_and_a_cancel_is_an_answer() {
    let mut w = Window::new();
    let asked = OpenPanel::files().multiple().of(&[FileType::CSV]);
    assert_eq!(w.open(asked.clone()), Ok(ReqId::new(1)));
    w.h.step();
    let ticket = w.held();
    w.h.host().with_jobs(|jobs| {
        assert_eq!(jobs[0].request, HostRequest::OpenPanel(asked));
        assert_eq!(jobs[0].executor(), Executor::Main);
    });
    let picked = opened(&["/tmp/a.csv", "/tmp/b.csv"]);
    assert!(w.h.host().answer(ticket, HostReply::Opened(picked.clone())));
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
    assert!(w.h.host().answer(
        save,
        HostReply::Saved(Saved::File(FileRef::at("/tmp/r.csv")))
    ));
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Ready {
            req: ReqId::new(1),
            value: Saved::File(FileRef::at("/tmp/r.csv"))
        }
    );
    w.save(SavePanel::new()).unwrap();
    w.h.step();
    let cancelled = w.held();
    assert!(
        w.h.host()
            .answer(cancelled, HostReply::Saved(Saved::Cancelled))
    );
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Ready {
            req: ReqId::new(2),
            value: Saved::Cancelled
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
            value: opened(&["/tmp/a.csv"])
        }
    );
    w.open(OpenPanel::files()).unwrap();
    w.h.step();
    w.h.step();
    assert_eq!(
        w.picked(),
        Remote::Ready {
            req: ReqId::new(2),
            value: Opened::Cancelled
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
            value: Saved::Cancelled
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
    assert!(
        w.h.host()
            .answer(ticket, HostReply::Opened(Opened::Cancelled))
    );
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
            .answer(import, HostReply::Opened(opened(&["/tmp/a.csv"])))
    );
    w.h.step();
    assert_eq!(
        w.picked(),
        Remote::Ready {
            req: ReqId::new(1),
            value: opened(&["/tmp/a.csv"])
        }
    );
    assert_eq!(w.save(SavePanel::new()), Ok(ReqId::new(2)), "free again");
    w.h.step();
    assert_eq!(w.h.host().tickets().len(), 1, "the export is held");
}

/// A panel that its own check refuses fails `Invalid` and is never held, as
/// on the system host.
#[test]
fn a_panel_its_check_refuses_fails_invalid() {
    let mut w = Window::new();
    w.save(SavePanel::new().in_directory("tmp")).unwrap();
    w.h.step();
    w.h.step();
    assert_eq!(
        w.saved(),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::App(HostError::Invalid("the directory is not absolute")),
            last: None,
        }
    );
    assert!(w.h.host().tickets().is_empty(), "never held");
}

/// One function of the app takes in the files of the open panel and those
/// opened from the Finder, with the names and the count of the refused. Both
/// sides are fakes here, given one value: that the system's two ways make
/// the same value is kui-host's to test, where one function reads both
/// (`file_url`).
#[test]
fn one_function_takes_in_the_panels_files_and_the_finders() {
    fn take_in(import: &mut Import, marks: &mut Marks, files: Files) {
        import.taken.edit(marks, |taken| taken.push(files));
    }
    let made = Cell::new(None);
    let mut h = Harness::with_root(Env::PANEL, Config::default(), |cx| {
        let (open, replies) = cx.host_call::<Opened>();
        let (save, _) = cx.host_call::<Saved>();
        let (url, _) = cx.host_call::<()>();
        let st = cx.insert_state(|cx| Import {
            picked: cx.local(Remote::Idle),
            open: Untracked::new(open),
            saved: cx.local(Remote::Idle),
            save: Untracked::new(save),
            taken: cx.local(Vec::new()),
            link: cx.local(Remote::Idle),
            url: Untracked::new(url),
            tick: cx.local(0),
        });
        cx.own_inbox(replies, st, |s: &mut Import, marks, reply| {
            reply.apply(&mut s.picked, marks);
            if let Remote::Ready {
                value: Opened::Files(files),
                ..
            } = s.picked.current()
            {
                let files = files.clone();
                take_in(s, marks, files);
            }
        });
        cx.on_app_event(move |cx, event| {
            if let AppEvent::OpenFiles(files) = event {
                cx.update(st, |s, marks| take_in(s, marks, files.clone()));
            }
        });
        made.set(Some(st));
        FilesView { st, paints: 0 }
    });
    let st = made.get().expect("setup ran");
    let sent = Files {
        refused: 1,
        ..files(&["/tmp/July 2026.csv", "/tmp/August 2026.csv"])
    };
    h.host().run_in_order(true);
    h.host().panels().pick_files(sent.clone());
    h.edit(|lease| {
        lease.update(st, |s, marks| {
            let panel = OpenPanel::files().multiple();
            s.open.get_mut().start(&mut s.picked, marks, panel)
        })
    })
    .expect("the state")
    .expect("started");
    h.steps(4);
    h.send(WindowEvent::App(AppEvent::OpenFiles(sent.clone())));
    h.steps(4);
    let lease = h.core_mut().lease();
    let taken = lease.state(st).expect("the state").taken.get(&lease);
    assert_eq!(*taken, [sent.clone(), sent]);
    let names: Vec<&str> = taken[1].files.iter().map(FileRef::name).collect();
    assert_eq!(names, ["July 2026.csv", "August 2026.csv"]);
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
            .answer(ticket, HostReply::Opened(opened(&["/tmp/a"])))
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
