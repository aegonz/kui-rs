//! the app's phase-1 login (k-design §2.5, K1r's exit), written against the
//! facade alone: `kui::prelude`, `kui::tokio` and `kui::testing`, on the
//! app's own multi-thread runtime. A click on Sign In shows the request
//! pending in the frame that handles the click; the server's reply shows on
//! a later frame, failed for a wrong password and ready for the right one.
//! The view reads the remote, so each change rebuilds it, and it logs what
//! each build saw.

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::collect_window_rects;
use kui::body::{Rd, lane};
use kui::core::node::NodeFlags;
use kui::prelude::*;
use kui::testing::{Env, Harness, shared_font_library};
use kui::tokio::{Call, Failure, Scope, Serve};
use kui::widgets::AppRoot;
use kui_reference::{AppStyles, app};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Session {
    user: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AuthError {
    Denied,
}

struct Credentials {
    user: String,
    password: String,
}

state! {
    /// The login screen's state: the session a view reads, the password the
    /// form holds, the call that signs in and the tasks that serve it.
    struct Login {
        session: Local<Remote<Session, AuthError>>,
        password: Untracked<String>,
        auth: Untracked<Call<Credentials, Session, AuthError>>,
        tasks: Untracked<Scope>,
    }
}

/// The Sign In button's reducer, on the UI thread at the produce point.
fn sign_in(login: &mut Login, marks: &mut Marks) {
    let password = login.password.get_mut().clone();
    let credentials = Credentials {
        user: "trader".to_owned(),
        password,
    };
    let _ = login
        .auth
        .get_mut()
        .try_start(&mut login.session, marks, credentials);
}

/// What each build of the view saw.
static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

fn seen() -> Vec<&'static str> {
    SEEN.lock().expect("the log").clone()
}

#[derive(PartialEq)]
struct LoginView {
    st: StateId<Login>,
}

impl Component for LoginView {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let shown = match rd.local(&rd.state(self.st).session) {
            Remote::Idle => "idle",
            Remote::Pending { .. } => "pending",
            Remote::Ready { .. } => "ready",
            Remote::Failed { .. } => "failed",
        };
        SEEN.lock().expect("the log").push(shown);
        let sign_in = Action::on(self.st, sign_in);
        ui.padding(EdgeInsets::all(16.0), |ui| {
            ui.add(Button::labeled("Sign In", AppStyles::IDS.body, sign_in));
        });
    }
}

/// Click Sign In: the step that delivers the click builds a frame that
/// sees the request pending.
fn click_sign_in(harness: &mut Harness) {
    let (_, _, _, button) = collect_window_rects(harness)
        .into_iter()
        .find(|(_, _, flags, _)| flags.contains(NodeFlags::FOCUSABLE))
        .expect("the Sign In button");
    let (x, y) = button.center();
    let before = seen().len();
    harness.pointer_click(x, y);
    let step = harness.step();
    assert!(step.builds >= 1, "the click's frame built: {step:?}");
    assert_eq!(
        seen()[before..],
        ["pending"],
        "the click's own frame shows the request pending"
    );
}

/// Step until the view has seen something other than pending.
fn reply(harness: &mut Harness) -> &'static str {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        harness.step();
        let last = *seen().last().expect("a build");
        if last != "pending" {
            return last;
        }
        assert!(Instant::now() < until, "no reply reached the view");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_click_shows_pending_in_its_frame_and_the_reply_on_a_later_one() {
    // main: the app's runtime; kui-tokio never makes one.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .on_thread_start(kui::tokio::worker_start)
        .enable_all()
        .build()
        .expect("a runtime");
    let handle = runtime.handle().clone();
    let app = app().fonts(shared_font_library());
    let mut harness = Harness::with_options(Env::PANEL, app.options(), |cx| {
        app.setup(cx, |cx| {
            let (auth, replies, server) = kui::tokio::call(cx.changes());
            let mut tasks = Scope::new(&handle);
            let opts = Serve::default().timeout(Duration::from_secs(10));
            tasks
                .spawn(move |cancel| {
                    server.serve(cancel, opts, |creds: Credentials| async move {
                        // The network's round trip.
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        if creds.password == "secret" {
                            Ok(Session { user: creds.user })
                        } else {
                            Err(AuthError::Denied)
                        }
                    })
                })
                .expect("an open scope");
            let st = cx.insert_state(|c| Login {
                session: c.local(Remote::Idle),
                password: Untracked::new(String::new()),
                auth: Untracked::new(auth),
                tasks: Untracked::new(tasks),
            });
            cx.own_inbox(replies, st, |s: &mut Login, marks, reply| {
                reply.apply(&mut s.session, marks);
            });
            LoginView { st }
        })
    });
    let st = harness
        .body::<AppRoot<LoginView>>(harness.root())
        .expect("the window's root is AppRoot<LoginView>")
        .component()
        .st;
    harness.steps(2);
    assert_eq!(seen().last(), Some(&"idle"));

    // A wrong password: pending in the click's frame, then failed.
    harness.edit(|lease| {
        lease
            .update(st, |s, _| *s.password.get_mut() = "guess".to_owned())
            .expect("the state");
    });
    harness.steps(1);
    click_sign_in(&mut harness);
    assert_eq!(reply(&mut harness), "failed");
    {
        let lease = harness.core_mut().lease();
        let session = lease.state(st).expect("the state").session.get(&lease);
        assert_eq!(session.error(), Some(&Failure::App(AuthError::Denied)));
    }

    // The right one: pending, then ready with the session.
    harness.edit(|lease| {
        lease
            .update(st, |s, _| *s.password.get_mut() = "secret".to_owned())
            .expect("the state");
    });
    harness.steps(1);
    click_sign_in(&mut harness);
    assert_eq!(reply(&mut harness), "ready");
    let lease = harness.core_mut().lease();
    let session = lease.state(st).expect("the state").session.get(&lease);
    assert_eq!(
        session.value(),
        Some(&Session {
            user: "trader".to_owned()
        })
    );
}
