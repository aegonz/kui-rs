//! the app's phase-1 login (k-design §2.5, K1r's exit), written against the
//! facade alone: `kui::prelude`, `kui::tokio` and `kui::testing`, on the
//! app's own multi-thread runtime. A click on Sign In shows the request
//! pending in the frame that handles the click; the server's reply shows on
//! a later frame, failed for a wrong password and ready for the right one.
//! The view reads the remote, so each change rebuilds it, and it logs what
//! each build saw. The password is typed as key presses into a password
//! field (`TextField::secure`), the node that takes text: the reducer reads
//! the real text from its value and clears it, and the value hands out no
//! selected text. The click's start finds the server parked: its wake is
//! held by the frame and made off it (F-497), and no outbox wake on the
//! window's thread is made directly (the count sees kui-tokio's outboxes and
//! calls only, not a scope's spawn or cancel).

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::collect_window_rects;
use kui::body::{Rd, lane};
use kui::core::input::Modifiers;
use kui::core::node::NodeFlags;
use kui::prelude::*;
use kui::testing::{Env, Harness, shared_font_library};
use kui::tokio::{Call, Scope, Serve};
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
    /// The login screen's state: the session a view reads, the password
    /// field's state, the call that signs in and the tasks that serve it.
    struct Login {
        session: Local<Remote<Session, AuthError>>,
        password: FieldState,
        auth: Untracked<Call<Credentials, Session, AuthError>>,
        tasks: Untracked<Scope>,
    }
}

/// The Sign In button's reducer, on the UI thread at the produce point: it
/// takes the password's real text from the field's value and clears it.
fn sign_in(login: &mut Login, marks: &mut Marks) {
    let password = login.password.edit(marks, |value| {
        let password = value.text().to_owned();
        let _ = value.clear();
        password
    });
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
            ui.column(Flex::column().gap(12.0), |ui| {
                ui.add(
                    TextField::of(Login::password(self.st), AppStyles::IDS.field)
                        .placeholder("Password")
                        .secure(true),
                );
                ui.add(Button::labeled("Sign In", AppStyles::IDS.body, sign_in));
            });
        });
    }
}

/// Click the password field, type `password` into it, and check what the
/// field holds: the real text in a secure value that hands out no
/// selection, in a node that takes text.
fn type_password(harness: &mut Harness, st: StateId<Login>, password: &str) {
    let (_, _, _, field) = collect_window_rects(harness)
        .into_iter()
        .find(|(_, _, flags, _)| flags.contains(NodeFlags::TEXT_INPUT))
        .expect("the password field takes text");
    let (x, y) = field.center();
    harness.pointer_click(x, y);
    harness.step();
    harness.key_text(password);
    harness.key_char('a', Modifiers::SUPER);
    harness.step();
    let lease = harness.core_mut().lease();
    let value = lease.state(st).expect("the state").password.get(&lease);
    assert_eq!(value.text(), password, "the value is the real text");
    assert!(value.is_secure());
    assert_eq!(value.selection().range(), 0..password.len());
    assert_eq!(value.selected_text(), "", "a password is never handed out");
}

/// Click Sign In: the step that delivers the click builds a frame that
/// sees the request pending.
fn click_sign_in(harness: &mut Harness) {
    let (_, _, _, button) = collect_window_rects(harness)
        .into_iter()
        .find(|(_, _, flags, _)| {
            flags.contains(NodeFlags::FOCUSABLE) && !flags.contains(NodeFlags::TEXT_INPUT)
        })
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
    // The harness's thread is the window's UI thread: a wake made directly
    // on it is counted (F-497).
    let _ui = kui::types::FramePath::Ui.enter();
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
                password: FieldState::new(c),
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

    // A wrong password: pending in the click's frame, then failed; the
    // field was cleared when it was sent.
    type_password(&mut harness, st, "guess");
    click_sign_in(&mut harness);
    assert_eq!(reply(&mut harness), "failed");
    {
        let lease = harness.core_mut().lease();
        let login = lease.state(st).expect("the state");
        assert_eq!(
            login.session.get(&lease).error(),
            Some(&Failure::App(AuthError::Denied))
        );
        assert!(
            login.password.get(&lease).is_empty(),
            "the field was cleared"
        );
    }

    // The right one: pending, then ready with the session.
    type_password(&mut harness, st, "secret");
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

    // The starts' wakes were held by their frames and made off them, and no
    // outbox or call wake was made directly on the UI thread.
    let wakes = kui::types::wake_defer::counts();
    assert!(wakes.deferred >= 1, "no start's wake was held: {wakes:?}");
    assert_eq!(
        (wakes.direct_on_ui, wakes.overflowed, wakes.held),
        (0, 0, 0),
        "{wakes:?}"
    );
}
