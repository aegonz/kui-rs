//! The host seam, headless (host-seam note §3.2, §3.5, B1a): a view's
//! `HostCall` in a harness window whose requests go to the fake host.
//!
//! - A request round-trips: pending in its own frame, one job held by the
//!   fake host, and its answer settles the remote on the next frame,
//!   repainting only its reader.
//! - `start` over a pending request cancels the old one's work first; the
//!   late answer to it is stale and changes nothing. `try_start` refuses
//!   while pending. `cancel` restores the value shown and reaches the host
//!   with the next request (a cancel of work already running owes no wake).
//! - A job dropped unanswered fails `Lost`; a failed one shows the
//!   service's error, keeping the value shown; a URL that may not open
//!   fails with the check's error.
//! - Removing the state cancels its pending request, and sends nothing
//!   once its answer has come; a closed host refuses starts and answers
//!   the requests still waiting `Closed`.
//! - An answer's apply can start the next request; an answer from another
//!   thread wakes the window and settles the remote.
//! - A covered window applies an answer with no frame.
//! - `host_send` queues a request nobody waits on, and its answer wakes
//!   nothing.
//! - Idle: no frame while a request waits, none after its answer, and
//!   steady frames after a reply allocate nothing.
//! - A request lives as long as its state (B2a's ruling): once its state
//!   is removed or its window closes, its executor would drop it unrun; a
//!   `host_send` still runs.
//! - The window's close handlers run at the loop's end, in order, once,
//!   and a request one starts leaves with the last hand-off.
//!
//! The hand-off at the window loop's step ends, the main-thread executor
//! and its wakes are B1b's: here the harness hands its window's outbox to
//! the fake host when the test asks (`Harness::host`).

use kui_app::CoreWindow;
use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::host::{
    Activate, Executor, HostCall, HostError, HostJob, HostRefused, HostReply, HostRequest, OpenUrl,
    Ticket,
};
use kui_core::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::lane::Paint;
use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked};
use kui_core::remote::{Failure, Remote, ReqId};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_host::app::host_calls::{HostCallCell, JobRoute};
use kui_host::app::host_seam::Seen;
use kui_host::app::window_loop::UiCore;
use kui_host::event::WindowEvent;
use kui_records::KindId;
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

type Opened = Remote<(), HostError>;

kui_core::state! {
    /// A link's state: the remote its view reads and the call that
    /// opens it.
    struct Link {
        opened: Local<Opened>,
        call: Untracked<HostCall<()>>,
        /// A URL the next answer's apply starts.
        next: Untracked<Option<&'static str>>,
    }
}

kui_core::state! {
    /// Something else the window shows, which no host answer touches.
    struct Other {
        n: Local<u64>,
    }
}

/// What a view draws: one square.
const SQUARE: [f32; 4] = [0.0, 0.0, 10.0, 10.0];

/// A node of `kind` with room for its square that declares a segment, so
/// its Paint runs.
fn painting(kind: u16) -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 1),
        ..MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec::default())
    }
}

/// A colour that follows the remote, so a changed remote writes records.
fn shade(opened: &Opened) -> Color {
    match opened {
        Remote::Idle => Color::rgb(0, 0, 0),
        Remote::Pending { req, .. } => Color::rgb(1, req.get() as u8, 0),
        Remote::Ready { req, .. } => Color::rgb(2, req.get() as u8, 0),
        Remote::Failed { req, .. } => Color::rgb(3, req.get() as u8, 0),
    }
}

/// The link's view: it paints what the remote shows, and counts its Paints.
struct LinkView {
    st: StateId<Link>,
    paints: u64,
}

impl Body for LinkView {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let color = shade(rd.local(&rd.state(self.st).opened));
        cx.fill_rect(SQUARE, kui_records::Paint::Literal(color));
    }
}

/// The other view: it reads only `Other`.
struct OtherView {
    st: StateId<Other>,
    paints: u64,
}

impl Body for OtherView {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let n = *rd.local(&rd.state(self.st).n);
        cx.fill_rect(
            SQUARE,
            kui_records::Paint::Literal(Color::rgb(n as u8, 9, 9)),
        );
    }
}

/// A settled window with the link's state and view, and the other's.
struct Window {
    h: Harness,
    st: StateId<Link>,
    other: StateId<Other>,
    view: NodeId,
    other_view: NodeId,
}

impl Window {
    fn new() -> Self {
        let mut h = Harness::new(Env::PANEL, ());
        let root = h.root();
        let (st, other, view, other_view) = h.edit(|lease| {
            let (call, replies) = lease.host_call::<()>();
            let st = lease.insert_state(|cx| Link {
                opened: cx.local(Remote::Idle),
                call: Untracked::new(call),
                next: Untracked::new(None),
            });
            lease.own_inbox(replies, st, |s: &mut Link, marks, reply| {
                reply.apply(&mut s.opened, marks);
                // An answer may start the next request from its apply,
                // which has no lease.
                if !s.opened.current().is_pending()
                    && let Some(url) = s.next.get_mut().take()
                {
                    let _ = s
                        .call
                        .get_mut()
                        .start(&mut s.opened, marks, OpenUrl::web(url));
                }
            });
            let other = lease.insert_state(|cx| Other { n: cx.local(0) });
            let view = lease
                .mount(Some(root), At::End, painting(1), LinkView { st, paints: 0 })
                .expect("a mount");
            let other_view = lease
                .mount(
                    Some(root),
                    At::End,
                    painting(2),
                    OtherView {
                        st: other,
                        paints: 0,
                    },
                )
                .expect("a mount");
            (st, other, view, other_view)
        });
        h.steps(16);
        let window = Self {
            h,
            st,
            other,
            view,
            other_view,
        };
        assert_eq!(window.paints(), (1, 1), "each view painted once");
        window
    }

    fn start(&mut self, url: &str) -> Result<ReqId, HostRefused> {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.call
                        .get_mut()
                        .start(&mut s.opened, marks, OpenUrl::web(url))
                })
            })
            .expect("the state")
    }

    /// [`Self::start`], on a lease taken directly: no iteration ends after
    /// it, so the request waits in the window's outbox, not handed off.
    fn start_not_handed_off(&mut self, url: &str) -> Result<ReqId, HostRefused> {
        let st = self.st;
        self.h
            .core_mut()
            .lease()
            .update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start(&mut s.opened, marks, OpenUrl::web(url))
            })
            .expect("the state")
    }

    fn try_start(&mut self, url: &str) -> Result<ReqId, HostRefused> {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.call
                        .get_mut()
                        .try_start(&mut s.opened, marks, OpenUrl::web(url))
                })
            })
            .expect("the state")
    }

    fn cancel(&mut self) -> Option<ReqId> {
        let st = self.st;
        self.h
            .edit(|lease| {
                lease.update(st, |s, marks| s.call.get_mut().cancel(&mut s.opened, marks))
            })
            .expect("the state")
    }

    /// Have the next answer's apply start `url`.
    fn start_next_from_the_apply(&mut self, url: &'static str) {
        let st = self.st;
        self.h
            .edit(|lease| lease.update(st, |s, _| *s.next.get_mut() = Some(url)))
            .expect("the state");
    }

    /// The ticket of the call's last request.
    fn ticket(&mut self) -> Option<Ticket> {
        let st = self.st;
        let lease = self.h.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .call
            .get(&lease)
            .ticket()
    }

    fn opened(&mut self) -> Opened {
        let st = self.st;
        let lease = self.h.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .opened
            .get(&lease)
            .clone()
    }

    fn revision(&mut self) -> u32 {
        let st = self.st;
        let lease = self.h.core_mut().lease();
        lease.state(st).expect("the state").opened.revision(&lease)
    }

    /// Each view's Paints so far: the link's, the other's.
    fn paints(&self) -> (u64, u64) {
        let link = self.h.body::<LinkView>(self.view).expect("the view");
        let other = self.h.body::<OtherView>(self.other_view).expect("the view");
        (link.paints, other.paints)
    }

    /// The one request the fake host holds: its ticket.
    fn held(&self) -> Ticket {
        let tickets = self.h.host().tickets();
        assert_eq!(tickets.len(), 1, "{tickets:?}");
        tickets[0]
    }
}

fn ready(req: u64) -> Opened {
    Remote::Ready {
        req: ReqId::new(req),
        value: (),
    }
}

/// A request round-trips: pending in its own frame, held by the fake host
/// as the open-URL request it is, and settled by its answer on the next
/// frame, which repaints the link's view and not the other.
#[test]
fn a_request_round_trips_through_the_fake_host() {
    let mut w = Window::new();
    assert_eq!(w.start("https://bank.example/link"), Ok(ReqId::new(1)));
    assert_eq!(
        w.opened(),
        Remote::Pending {
            req: ReqId::new(1),
            last: None,
            error: None,
        },
        "pending in the frame that started it"
    );
    w.h.step();
    assert_eq!(w.paints(), (2, 1), "the pending state painted");
    let ticket = w.held();
    assert_eq!(Some(ticket), w.ticket());
    w.h.host().with_jobs(|jobs| {
        assert_eq!(
            jobs[0].request,
            HostRequest::OpenUrl(OpenUrl::web("https://bank.example/link"))
        );
        assert!(jobs[0].reply.is_some(), "someone waits for this answer");
    });
    assert_eq!(
        w.h.host().seen(),
        [Seen::Request {
            ticket,
            on: Executor::Main
        }]
    );
    let waiting = w.h.steps(8);
    assert_eq!(waiting.frames, 0, "no frame while the request waits");
    assert!(w.h.host().answer(ticket, HostReply::Done));
    w.h.step();
    assert_eq!(w.opened(), ready(1));
    assert_eq!(w.paints(), (3, 1), "only the reader repainted");
    assert_eq!(w.h.steps(8).frames, 0, "idle after the answer");
}

/// `start` over a pending request queues a cancel of its work before the
/// new request: the fake host takes the old one out unanswered. An answer
/// to a superseded request that the host had already taken lands late and
/// changes nothing.
#[test]
fn a_superseding_start_cancels_the_old_request_and_its_late_answer_is_stale() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let a = w.held();
    w.start("https://b.example").unwrap();
    let b = w.held();
    assert_eq!(
        w.h.host().seen(),
        [
            Seen::Request {
                ticket: a,
                on: Executor::Main
            },
            Seen::Cancel {
                ticket: a,
                held: true
            },
            Seen::Request {
                ticket: b,
                on: Executor::Main
            },
        ]
    );
    // A third request supersedes `b`, which the host already took to work
    // on: its cancel finds nothing held, and its late answer is stale.
    let taken = w.h.take_host_jobs();
    w.start("https://c.example").unwrap();
    let c = w.held();
    assert!(w.h.host().answer(c, HostReply::Done));
    w.h.step();
    assert_eq!(w.opened(), ready(3));
    let (revision, paints) = (w.revision(), w.paints());
    for job in taken {
        assert!(job.answer(Err(HostError::NoHandler)));
    }
    w.h.step();
    assert_eq!(w.opened(), ready(3), "the late answer is stale");
    assert_eq!(w.revision(), revision, "and marks nothing");
    assert_eq!(w.paints(), paints);
    assert_eq!(
        w.h.host().seen().last(),
        Some(&Seen::Request {
            ticket: c,
            on: Executor::Main
        })
    );
    assert!(w.h.host().seen().contains(&Seen::Cancel {
        ticket: b,
        held: false
    }));
}

#[test]
fn try_start_is_refused_busy_while_a_request_is_pending() {
    let mut w = Window::new();
    assert_eq!(w.try_start("https://a.example"), Ok(ReqId::new(1)));
    let revision = w.revision();
    assert_eq!(w.try_start("https://b.example"), Err(HostRefused::Busy));
    assert_eq!(w.revision(), revision, "a refusal changes nothing");
    let ticket = w.held();
    w.h.host().answer(ticket, HostReply::Done);
    w.h.step();
    assert_eq!(w.try_start("https://b.example"), Ok(ReqId::new(2)));
}

/// A cancel restores the value shown. Its request had left the window
/// for the host, so the cancel owes no wake (no B1b service can end work
/// already running): it reaches the host with the next request, which
/// takes the cancelled one out first.
#[test]
fn a_cancel_restores_the_value_shown_and_reaches_the_host_quietly() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let first = w.held();
    w.h.host().answer(first, HostReply::Done);
    w.h.step();
    w.start("https://b.example").unwrap();
    let second = w.held();
    let wakes = w.h.host().main_wakes();
    assert_eq!(w.cancel(), Some(ReqId::new(2)));
    assert_eq!(w.cancel(), None, "nothing pending");
    assert_eq!(w.opened(), ready(2), "the value shown, kept");
    assert_eq!(w.ticket(), None);
    assert_eq!(w.h.host().main_wakes(), wakes, "the cancel woke nothing");
    assert_eq!(w.h.host().tickets(), [second], "not yet seen");
    w.h.edit(|lease| lease.host_send(Activate));
    assert_eq!(w.h.host().main_wakes(), wakes + 1, "the request's wake");
    let seen = w.h.host().seen();
    assert_eq!(
        seen[seen.len() - 2],
        Seen::Cancel {
            ticket: second,
            held: true
        },
        "the cancel first"
    );
    assert!(matches!(seen.last(), Some(Seen::Request { .. })));
    assert!(!w.h.host().tickets().contains(&second));
}

/// A job dropped unanswered fails `Lost`; a failed one shows the
/// service's error and keeps the value shown.
#[test]
fn a_dropped_job_fails_lost_and_a_failed_one_shows_its_error() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let ticket = w.held();
    assert!(w.h.host().drop_job(ticket));
    w.h.step();
    assert_eq!(w.opened().error(), Some(&Failure::Lost));

    w.start("https://a.example").unwrap();
    let ticket = w.held();
    w.h.host().answer(ticket, HostReply::Done);
    w.h.step();
    w.start("https://b.example").unwrap();
    let ticket = w.held();
    assert!(w.h.host().fail(ticket, HostError::NoHandler));
    w.h.step();
    assert_eq!(
        w.opened(),
        Remote::Failed {
            req: ReqId::new(3),
            error: Failure::App(HostError::NoHandler),
            last: Some(()),
        }
    );
}

/// A URL that may not open is answered the check's error at once, as the
/// system host answers it, and is never held.
#[test]
fn a_url_that_may_not_open_fails_with_the_checks_error() {
    let mut w = Window::new();
    w.start("javascript:alert(1)").unwrap();
    assert!(w.h.host().tickets().is_empty(), "refused, not held");
    w.h.step();
    assert_eq!(
        w.opened().error(),
        Some(&Failure::App(HostError::Invalid(
            "only an http or https URL opens here"
        )))
    );
}

/// The note's worked example: an answer's apply (no lease) starts the next
/// request, which the host receives like any other.
#[test]
fn an_answer_can_start_the_next_request_from_its_apply() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let a = w.held();
    w.start_next_from_the_apply("https://b.example");
    assert!(w.h.host().answer(a, HostReply::Done));
    w.h.step();
    assert_eq!(
        w.opened(),
        Remote::Pending {
            req: ReqId::new(2),
            last: Some(()),
            error: None,
        },
        "the apply settled the first and started the second"
    );
    let b = w.held();
    assert_ne!(a, b);
    assert_eq!(
        w.h.host().seen().last(),
        Some(&Seen::Request {
            ticket: b,
            on: Executor::Main
        })
    );
    assert!(w.h.host().answer(b, HostReply::Done));
    w.h.step();
    assert_eq!(w.opened(), ready(2));
}

/// An answer from another thread wakes the idle window for one frame,
/// which settles the remote.
#[test]
fn an_answer_from_another_thread_settles_the_remote() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    w.h.step();
    let jobs = w.h.take_host_jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(w.h.steps(8).frames, 0, "idle while it waits");
    let answered = std::thread::spawn(move || {
        let mut all = true;
        for job in jobs {
            all &= job.answer(Ok(HostReply::Done));
        }
        all
    })
    .join()
    .expect("the answering thread");
    assert!(answered);
    assert_eq!(w.h.step().frames, 1, "the answer woke one frame");
    assert_eq!(w.opened(), ready(1));
    assert_eq!(w.paints(), (3, 1), "only the reader repainted");
}

/// Removing the state drops its call, whose cancel follows the request to
/// the host (quietly: it reaches the host with the next request); the
/// reply inbox closes with the state, so a late answer goes nowhere.
#[test]
fn removing_the_state_cancels_its_request() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let ticket = w.held();
    let taken = w.h.take_host_jobs();
    let st = w.st;
    let wakes = w.h.host().main_wakes();
    assert!(w.h.edit(|lease| lease.remove_state(st)));
    assert_eq!(w.h.host().main_wakes(), wakes, "the cancel woke nothing");
    w.h.edit(|lease| lease.host_send(Activate));
    let seen = w.h.host().seen();
    assert_eq!(
        seen[seen.len() - 2],
        Seen::Cancel {
            ticket,
            held: false
        }
    );
    for job in taken {
        assert!(job.answer(Ok(HostReply::Done)), "the sink takes it");
    }
}

/// Removing a state whose request has its answer sends the host nothing:
/// no cancel for work that has ended.
#[test]
fn removing_a_state_whose_request_was_answered_sends_nothing() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let ticket = w.held();
    assert!(w.h.host().answer(ticket, HostReply::Done));
    w.h.step();
    assert_eq!(w.opened(), ready(1));
    let st = w.st;
    assert!(w.h.edit(|lease| lease.remove_state(st)));
    assert!(!w.h.host_outbox().is_waiting(), "no cancel queued");
    assert_eq!(
        w.h.host().seen(),
        [Seen::Request {
            ticket,
            on: Executor::Main
        }]
    );
}

/// Once the window's host has ended, the requests still waiting in the
/// outbox answer `Closed`, and a start is refused `Closed`, changing
/// nothing.
#[test]
fn a_closed_host_refuses_starts_and_answers_waiting_requests_closed() {
    let mut w = Window::new();
    w.start_not_handed_off("https://a.example").unwrap();
    assert!(w.h.host_outbox().is_waiting());
    w.h.host_outbox().close();
    w.h.step();
    assert_eq!(
        w.opened(),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::Closed,
            last: None
        }
    );
    let revision = w.revision();
    assert_eq!(w.start("https://b.example"), Err(HostRefused::Closed));
    assert_eq!(w.revision(), revision, "a refused start changes nothing");
    assert!(w.h.host().tickets().is_empty());
    assert!(w.h.host().seen().is_empty(), "nothing was ever handed off");
}

/// A covered window applies an answer at once, with no frame: the push
/// into a one-reply inbox fills it, which a covered window ingests on.
#[test]
fn a_covered_window_applies_an_answer_with_no_frame() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    w.h.step();
    let ticket = w.held();
    w.h.send(WindowEvent::Occluded { occluded: true });
    let now = w.h.now();
    w.h.run_until(now);
    let (builds, presents, ingests) = (w.h.core().builds(), w.h.presents(), w.h.core().ingests());
    assert!(w.h.host().answer(ticket, HostReply::Done));
    let now = w.h.now();
    w.h.run_until(now);
    assert!(w.h.core().ingests() > ingests, "it ingested the answer");
    assert_eq!(w.h.core().builds(), builds, "with no frame");
    assert_eq!(w.h.presents(), presents);
    assert_eq!(w.opened(), ready(1));
}

/// `host_send` queues a request with no reply; its answer wakes nothing.
#[test]
fn host_send_queues_a_request_nobody_waits_on() {
    let mut w = Window::new();
    w.h.edit(|lease| lease.host_send(Activate));
    w.h.step();
    let ticket = w.held();
    w.h.host().with_jobs(|jobs| {
        assert!(jobs[0].reply.is_none());
        assert_eq!(jobs[0].request, HostRequest::Activate(Activate));
    });
    assert!(w.h.host().answer(ticket, HostReply::Done));
    assert_eq!(w.h.steps(8).frames, 0, "the answer woke nothing");
}

/// After a round trip, steady frames (the other view's, each tick)
/// allocate nothing on the app side or in the renderer's own work.
#[test]
fn steady_frames_after_a_reply_allocate_nothing() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let ticket = w.held();
    w.h.host().answer(ticket, HostReply::Done);
    let settled = w.h.step();
    assert_eq!(w.opened(), ready(1));
    assert_eq!(settled.frames, 1);
    let other = w.other;
    let mut n = 0_u64;
    w.h.assert_no_allocs(120, |h| {
        n += 1;
        h.edit(|lease| lease.update(other, |s, marks| s.n.set(marks, n)));
    });
    assert_eq!(w.h.steps(8).frames, 0, "idle again");
}

/// Two starts in one step: the first request is still in the window's
/// outbox when the second supersedes it, so it is removed there. A host
/// that runs each request as it arrives (an executor running a batch in
/// order) opens only the second, and sees no cancel.
#[test]
fn two_starts_in_one_step_open_only_the_second() {
    let mut w = Window::new();
    w.h.host().run_in_order(true);
    let st = w.st;
    w.h.edit(|lease| {
        lease
            .update(st, |s, marks| {
                let call = s.call.get_mut();
                call.start(&mut s.opened, marks, OpenUrl::web("https://a.example"))
                    .expect("started");
                call.start(&mut s.opened, marks, OpenUrl::web("https://b.example"))
                    .expect("started");
            })
            .expect("the state");
    });
    let opened = w.h.host().with_ran(|jobs| {
        jobs.iter()
            .map(|job| match &job.request {
                HostRequest::OpenUrl(open) => open.url.clone(),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(opened, ["https://b.example"], "a never reached the host");
    assert_eq!(w.h.host().seen().len(), 1, "one request, no cancel");
    w.h.step();
    assert_eq!(w.opened(), ready(2), "the second's answer");
}

/// A request started in a state mounted and removed in the same step never
/// leaves the window: the cancel removes it from the outbox, and nothing
/// reaches the host, not even the cancel.
#[test]
fn a_mount_then_remove_in_one_step_sends_nothing() {
    let mut w = Window::new();
    w.h.host().run_in_order(true);
    w.h.edit(|lease| {
        let (call, replies) = lease.host_call::<()>();
        let st = lease.insert_state(|cx| Link {
            opened: cx.local(Remote::Idle),
            call: Untracked::new(call),
            next: Untracked::new(None),
        });
        lease.own_inbox(replies, st, |s: &mut Link, marks, reply| {
            reply.apply(&mut s.opened, marks);
        });
        lease
            .update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start(&mut s.opened, marks, OpenUrl::web("https://a.example"))
            })
            .expect("the state")
            .expect("started");
        assert!(lease.remove_state(st));
    });
    assert!(w.h.host().seen().is_empty(), "nothing left the window");
    assert!(w.h.host().with_ran(<[HostJob]>::is_empty));
    assert!(!w.h.host_outbox().is_waiting());
}

/// A request started in a covered window's ingest (an answer's apply
/// starting the next) reaches the host at the end of that iteration, with
/// no frame and no input: the loop's catch-all hand-off.
#[test]
fn a_request_from_a_covered_ingest_reaches_the_host_with_no_frame() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    w.h.step();
    let a = w.held();
    w.h.send(WindowEvent::Occluded { occluded: true });
    let now = w.h.now();
    w.h.run_until(now);
    w.start_next_from_the_apply("https://b.example");
    let (builds, presents) = (w.h.core().builds(), w.h.presents());
    let wakes = w.h.host().main_wakes();
    assert!(w.h.host().answer(a, HostReply::Done));
    let now = w.h.now();
    w.h.run_until(now);
    let b = w.held();
    assert_ne!(a, b, "the apply's request reached the host");
    assert_eq!(w.h.host().main_wakes(), wakes + 1, "one main wake for it");
    assert_eq!(w.h.core().builds(), builds, "with no frame");
    assert_eq!(w.h.presents(), presents);
}

/// While a request waits and after its answer, an idle window runs no
/// frame and wakes no main thread.
#[test]
fn an_idle_window_wakes_no_main_thread() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    w.h.step();
    let ticket = w.held();
    let wakes = w.h.host().main_wakes();
    assert_eq!(wakes, 1, "the request's one wake");
    assert_eq!(w.h.steps(8).frames, 0);
    assert_eq!(w.h.host().main_wakes(), wakes, "none while it waits");
    assert!(w.h.host().answer(ticket, HostReply::Done));
    w.h.step();
    assert_eq!(w.h.steps(8).frames, 0, "idle after the answer");
    assert_eq!(w.h.host().main_wakes(), wakes, "none after it");
}

/// A Copy then an Open URL from one handler: the window writes the copy
/// into its cell before it hands off the request, so an executor, which
/// takes a window's jobs and then makes the calls the window owes, makes
/// the copy first.
#[test]
fn a_copy_then_an_open_from_one_handler_reach_the_host_in_order() {
    struct Order(std::sync::Mutex<Vec<&'static str>>);
    impl JobRoute for Order {
        fn main_jobs(&self, cell: &HostCallCell) {
            let mut jobs = Vec::new();
            cell.take_jobs(&mut jobs);
            let mut order = self.0.lock().unwrap();
            if cell
                .take_if_queued()
                .is_some_and(|calls| calls.clipboard.is_some())
            {
                order.push("copy");
            }
            order.extend(jobs.iter().map(|_| "open"));
        }

        fn worker(&self, _job: HostJob) {}
    }
    let order = std::sync::Arc::new(Order(std::sync::Mutex::new(Vec::new())));
    let (cell, _) = HostCallCell::counting_routed(
        kui_host::window::WindowId::next(),
        std::sync::Arc::clone(&order) as std::sync::Arc<dyn JobRoute>,
    );
    let mut h =
        Harness::with_attached(Env::PANEL, kui_core::phase::Config::default(), (), |core| {
            core.with_host_calls(cell)
        });
    h.edit(|lease| {
        lease.write_clipboard("copied");
        lease.host_send(OpenUrl::web("https://a.example"));
    });
    assert_eq!(*order.0.lock().unwrap(), ["copy", "open"]);
}

/// B2a's ruling, a request lives as long as its state (host-seam note
/// §3.2's cancellation table): once its state is removed, or its window
/// closes, nobody can see its answer, and its executor, which asks just
/// before it runs a job, drops it unrun. A request sent for its effect
/// alone (`host_send`) is still wanted after its window has closed. The
/// control: while its state lives, a request is wanted.
#[test]
fn a_request_is_wanted_while_its_state_lives() {
    let mut w = Window::new();
    w.start("https://a.example").unwrap();
    let taken = w.h.take_host_jobs();
    assert_eq!(taken.len(), 1);
    assert!(taken[0].wanted(), "the control: its state lives");
    let st = w.st;
    assert!(w.h.edit(|lease| lease.remove_state(st)));
    assert!(!taken[0].wanted(), "its state was removed");

    let mut w = Window::new();
    w.start("https://b.example").unwrap();
    w.h.edit(|lease| lease.host_send(Activate));
    let taken = w.h.take_host_jobs();
    assert_eq!(taken.len(), 2);
    assert!(taken.iter().all(HostJob::wanted), "the control");
    drop(w);
    assert!(!taken[0].wanted(), "its window closed");
    assert!(taken[1].wanted(), "a send nobody waits on still runs");
}

/// The window's close handlers (`SetupCx::on_close`) run as its loop ends
/// (`UiCore::finish`), with the lease, in registration order, and once; a
/// request one starts reaches the host with the last hand-off, after
/// them. The control: before the end nothing runs and nothing reaches the
/// host.
#[test]
fn close_handlers_run_at_the_end_before_the_last_hand_off() {
    use std::sync::{Arc, Mutex};

    let order = Arc::new(Mutex::new(Vec::new()));
    let (first, second) = (Arc::clone(&order), Arc::clone(&order));
    let mut h = Harness::with_root(Env::PANEL, kui_core::phase::Config::default(), move |cx| {
        cx.on_close(move |lease| {
            first.lock().unwrap().push("first");
            lease.host_send(Activate);
        });
        cx.on_close(move |_| second.lock().unwrap().push("second"));
    });
    h.steps(4);
    assert!(order.lock().unwrap().is_empty(), "the control");
    assert!(h.host().seen().is_empty(), "the control");
    <CoreWindow as UiCore<()>>::finish(h.core_mut());
    assert_eq!(*order.lock().unwrap(), ["first", "second"]);
    assert!(
        matches!(
            h.host().seen()[..],
            [Seen::Request {
                on: Executor::Main,
                ..
            }]
        ),
        "{:?}",
        h.host().seen()
    );
    h.host().with_jobs(|jobs| {
        assert_eq!(jobs[0].request, HostRequest::Activate(Activate));
    });
    <CoreWindow as UiCore<()>>::finish(h.core_mut());
    assert_eq!(order.lock().unwrap().len(), 2, "once");
}
