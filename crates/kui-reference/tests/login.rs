//! An app's sign-in (k-design §2.5, K1r's exit), written against the
//! facade alone: `kui::prelude`, `kui::tokio` and `kui::testing`, on the
//! app's own multi-thread runtime. A click on Sign In shows the request
//! pending in the frame that handles the click; the server's reply shows on
//! a later frame, failed for a wrong password and ready for the right one.
//! The view reads the remote, so each change rebuilds it, and it logs what
//! each build saw. The password is typed as key presses into a password
//! field (`TextField::secure`), the node that takes text: the reducer reads
//! the real text from its value and clears it once the request has gone,
//! and the value hands out no selected text. The click's start finds the
//! server parked: its wake is held by the frame and made off it (F-497),
//! and no outbox wake on the window's thread is made directly (the count
//! sees kui-tokio's outboxes and calls only, not a scope's spawn or
//! cancel). A click while a request is pending sends nothing and shows
//! "Try again" until the reply lands. Once the server has gone, a click
//! sends nothing: the view shows the refusal and the field keeps the
//! password.

mod common;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::collect_window_rects;
use kui::core::input::Modifiers;
use kui::core::node::NodeFlags;
use kui::prelude::*;
use kui::testing::{Env, Harness, fonts_for};
use kui::tokio::{Call, Refused, Scope, Serve};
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
    /// field's state, the last press's refusal, the call that signs in and
    /// the tasks that serve it. It is made in the window's setup and lives
    /// as long as the window, and so do its tasks: in the state of a page
    /// or a sheet, its unmount would end a request half sent. Closing the
    /// window ends them too, which a sign-in can afford; a write takes the
    /// scope that kui-tokio's docs describe.
    struct Login {
        session: Local<Remote<Session, AuthError>>,
        password: FieldState,
        refused: Local<Option<Refused>>,
        auth: Untracked<Call<Credentials, Session, AuthError>>,
        tasks: Untracked<Scope>,
    }
}

/// The Sign In button's reducer, on the UI thread at the produce point: it
/// takes the password's real text from the field's value and clears the
/// field once the request has gone. A refusal sent nothing: the view shows
/// it, and the field keeps the password for a retry (`Closed`: the server
/// has gone).
fn sign_in(login: &mut Login, marks: &mut Marks) {
    let password = (login.password.value).edit_if(marks, |value| (value.text().to_owned(), false));
    let credentials = Credentials {
        user: "demo".to_owned(),
        password,
    };
    let started = login
        .auth
        .get_mut()
        .try_start(&mut login.session, marks, credentials);
    if started.is_ok() {
        let _ = login.password.clear(marks);
    }
    let refused = started.err();
    login.refused.edit_if(marks, |shown| {
        let changed = *shown != refused;
        *shown = refused;
        ((), changed)
    });
}

/// What each build of the view saw: the remote's state, or the refusal's
/// label it laid out.
static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// While set, the server's handler holds its reply, so a second click
/// meets the request still pending.
static HOLD: AtomicBool = AtomicBool::new(false);

fn seen() -> Vec<&'static str> {
    SEEN.lock().expect("the log").clone()
}

#[derive(PartialEq)]
struct LoginView {
    st: StateId<Login>,
}

impl Component for LoginView {
    fn view(&self, ui: &mut Ui<'_>) {
        let login = ui.state(self.st);
        let refused = match *ui.read(&login.refused) {
            Some(Refused::Closed) => Some("Sign-in is unavailable"),
            Some(_) => Some("Try again"),
            None => None,
        };
        let shown = match (refused, ui.read(&login.session)) {
            (Some(label), _) => label,
            (None, Remote::Idle) => "idle",
            (None, Remote::Pending { .. }) => "pending",
            (None, Remote::Ready { .. }) => "ready",
            (None, Remote::Failed { .. }) => "failed",
        };
        SEEN.lock().expect("the log").push(shown);
        let sign_in = Action::on(self.st, sign_in);
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(12.0).show(|ui| {
                ui.add(
                    TextField::of(Login::password(self.st), AppStyles::IDS.body)
                        .placeholder("Password")
                        .secure(true),
                );
                ui.add(Button::labeled("Sign In", AppStyles::IDS.body, sign_in));
                if let Some(label) = refused {
                    ui.add(Label::text(label, AppStyles::IDS.body));
                }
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

/// Click Sign In: the step that delivers the click builds one frame, which
/// shows `shown` (the request pending, or its refusal).
fn click_sign_in(harness: &mut Harness, shown: &str) {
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
    assert_eq!(seen()[before..], [shown], "the click's own frame shows it");
}

/// Step until the view has seen something other than `waiting` (the
/// request pending, or a refusal shown while it is).
fn reply(harness: &mut Harness, waiting: &str) -> &'static str {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        harness.step();
        let last = *seen().last().expect("a build");
        if last != waiting {
            return last;
        }
        assert!(Instant::now() < until, "no reply reached the view");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// End the server through its scope's hard cancel, and wait until its
/// task has gone.
fn end_server(harness: &mut Harness, st: StateId<Login>) {
    harness
        .edit(|lease| lease.update(st, |s: &mut Login, _| s.tasks.get_mut().cancel()))
        .expect("the state");
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let lease = harness.core_mut().lease();
        let live = lease.state(st).expect("the state").tasks.get(&lease).live();
        if live == 0 {
            return;
        }
        assert!(Instant::now() < until, "the server's task lived on");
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
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let mut harness = Harness::with_options(Env::PANEL, app.options(), |cx| {
        app.setup(cx, |cx| {
            let (auth, replies, server) = kui::tokio::call(cx.changes());
            let mut tasks = Scope::new(&handle);
            let opts = Serve::default().timeout(Duration::from_secs(10));
            tasks
                .spawn(move |cancel| {
                    server.serve(cancel, opts, |creds: Credentials| async move {
                        while HOLD.load(Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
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
                refused: c.local(None),
                auth: Untracked::new(auth),
                tasks: Untracked::new(tasks),
            });
            // A reply ends the pending request, and with it a `Busy`
            // refusal's "Try again".
            cx.own_inbox(replies, st, |s: &mut Login, marks, reply| {
                reply.apply(&mut s.session, marks);
                s.refused.edit_if(marks, |shown| {
                    let changed = shown.is_some();
                    *shown = None;
                    ((), changed)
                });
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
    click_sign_in(&mut harness, "pending");
    assert_eq!(reply(&mut harness, "pending"), "failed");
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

    // The right one: pending. The handler holds its reply, so a second
    // click meets the request pending: refused `Busy`, it sends nothing and
    // shows "Try again" until the reply lands, which shows ready with the
    // session and clears the refusal.
    HOLD.store(true, Ordering::Release);
    type_password(&mut harness, st, "secret");
    click_sign_in(&mut harness, "pending");
    click_sign_in(&mut harness, "Try again");
    {
        let lease = harness.core_mut().lease();
        let login = lease.state(st).expect("the state");
        assert_eq!(*login.refused.get(&lease), Some(Refused::Busy));
        assert!(login.session.get(&lease).is_pending());
    }
    HOLD.store(false, Ordering::Release);
    assert_eq!(reply(&mut harness, "Try again"), "ready");
    let signed_in = Some(Session {
        user: "demo".to_owned(),
    });
    {
        let lease = harness.core_mut().lease();
        let login = lease.state(st).expect("the state");
        assert_eq!(login.session.get(&lease).value(), signed_in.as_ref());
        assert_eq!(*login.refused.get(&lease), None, "the reply cleared it");
    }

    // The starts' wakes were held by their frames and made off them, and no
    // outbox or call wake was made directly on the UI thread.
    let wakes = kui::types::wake_defer::counts();
    assert!(wakes.deferred >= 1, "no start's wake was held: {wakes:?}");
    assert_eq!(
        (wakes.direct_on_ui, wakes.overflowed, wakes.held),
        (0, 0, 0),
        "{wakes:?}"
    );

    // The server gone (its scope's hard cancel ended its task): a click
    // sends nothing. Its frame shows the refusal, the session keeps what it
    // showed, and the field keeps the password for a retry.
    end_server(&mut harness, st);
    harness.step();
    type_password(&mut harness, st, "again");
    click_sign_in(&mut harness, "Sign-in is unavailable");
    let lease = harness.core_mut().lease();
    let login = lease.state(st).expect("the state");
    assert_eq!(*login.refused.get(&lease), Some(Refused::Closed));
    assert_eq!(
        login.password.text(&lease),
        "again",
        "the field keeps the password"
    );
    assert_eq!(login.session.get(&lease).value(), signed_in.as_ref());
}
