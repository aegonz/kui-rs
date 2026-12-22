//! [`Request`]: a request's value with one status line, or what stands in
//! its place while there is none: a loading figure, or the error, offline
//! and stopped blocks.

mod sources;
mod status;
#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Duration;

use kui_core::cells::Local;
use kui_core::layout::Align2;
use kui_core::node::NodeId;
use kui_core::phase::{ErasedStateId, Lease, Lens, State, StateId};
use kui_core::remote::{Failure, Reach, Remote, ReqId};
use kui_text::StyleId;

pub use sources::{ReachSource, UpdatedSource};

use crate::button::{Button, Click};
use crate::icon::Glyph;
use crate::notice::EmptyView;
use crate::skeleton::Skeleton;
use crate::spinner::{SHOW_AFTER, Spinner};
use crate::ui::{Lay, Ui};
use crate::widget::{Component, OwnCx};
use sources::Pending;
use status::{Says, StatusLine};

/// A loading spinner's size in the content's place, in points.
const LOADING_SIZE: f32 = 24.0;
/// The space between the status line's text, its Retry key and its spinner.
const GAP: f32 = 8.0;
/// The content's key: the same in every state that shows a value, so a
/// refresh or a failure keeps its nodes, its scroll, its focus and its text.
const CONTENT: u64 = 0x636f_6e74_656e_7473;
/// The empty view's key, beside the content's.
const EMPTY: u64 = 0x0065_6d70_7479;
/// The block's key, in the content's place while there is no value.
const BLOCK: u64 = 0x0062_6c6f_636b;

/// What stands in the content's place while there is no value: `Idle`
/// while nothing was asked (whatever the reach), else the first that
/// applies of `Stopped`, `Offline`, `Failed` and `Loading`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    /// Nothing asked yet: the app's idle view.
    Idle,
    /// The first answer is awaited: a loading figure.
    Loading,
    /// It failed, or retries a failure: the error block, with Retry.
    Failed,
    /// Its server cannot be reached: the offline block, with Retry once a
    /// request failed (also while it retries).
    Offline,
    /// Its service has stopped: the stopped block, with Retry once a
    /// request failed (also while it retries).
    Stopped,
}

impl Block {
    /// The block for `remote`, with no value, with its server at `reach`.
    fn of<T, E>(remote: &Remote<T, E>, reach: Reach) -> Self {
        if matches!(remote, Remote::Idle) {
            return Self::Idle;
        }
        match reach {
            Reach::Stopped => Self::Stopped,
            Reach::Offline => Self::Offline,
            _ if remote.error().is_some() || remote.retrying().is_some() => Self::Failed,
            _ => Self::Loading,
        }
    }
}

/// How a request's failure is worded: [`Failure`]'s own words by default,
/// which give an app error through its `Display`.
pub type Describe<E> = fn(&Failure<E>, &mut fmt::Formatter<'_>) -> fmt::Result;

/// A failure, in the words its [`Describe`] gives.
struct Reason<'a, E> {
    failure: &'a Failure<E>,
    describe: Describe<E>,
}

impl<E> fmt::Display for Reason<'_, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.describe)(self.failure, f)
    }
}

/// [`Failure`]'s own words.
fn failure_words<E: fmt::Display>(failure: &Failure<E>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(failure, f)
}

/// The words a [`Request`] says: its status line's and its blocks'. An app
/// gives its own with [`Request::words`] (a `static`: the presenter
/// compares them by address first, then by value).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestWords {
    /// The service has stopped (status line).
    pub stopped: &'static str,
    /// The server cannot be reached (status line).
    pub offline: &'static str,
    /// The link is opening again (status line).
    pub reconnecting: &'static str,
    /// Before the time the value was loaded ("Loaded at 12:04").
    pub loaded_at: &'static str,
    /// Before the time of an up-to-date value ("Updated 12:04").
    pub updated: &'static str,
    /// Before the reason a refresh failed.
    pub could_not_refresh: &'static str,
    /// The error block's title, when there is no value.
    pub could_not_load: &'static str,
    /// The offline block's title.
    pub offline_title: &'static str,
    /// The offline block's line.
    pub offline_text: &'static str,
    /// The stopped block's title.
    pub stopped_title: &'static str,
    /// The Retry key's label.
    pub retry: &'static str,
}

impl RequestWords {
    /// In English.
    pub const ENGLISH: Self = Self {
        stopped: "The service has stopped.",
        offline: "Offline.",
        reconnecting: "Reconnecting.",
        loaded_at: "Loaded at",
        updated: "Updated",
        could_not_refresh: "Could not refresh:",
        could_not_load: "Could not load",
        offline_title: "Offline",
        offline_text: "It loads once the connection is back.",
        stopped_title: "Not available",
        retry: "Retry",
    };
}

/// The default words, as one address.
static ENGLISH: RequestWords = RequestWords::ENGLISH;

/// How an app shows a request's value of type `T`: data, compared as a
/// component's props are, never a closure that captures.
pub trait RequestView<T>: PartialEq + Send + 'static {
    /// Show `value`. It runs in the presenter's Build, under one key in
    /// every state that shows a value, so its nodes stay as they are. They
    /// stand in a stack that fills the presenter's room: lay out several
    /// in a column or a row of their own.
    fn view(&self, ui: &mut Ui<'_>, value: &T);

    /// Whether `value` has nothing to show: then [`Self::empty`] stands in
    /// its place, with the same status line.
    fn is_empty(&self, _value: &T) -> bool {
        false
    }

    /// What stands in place of an empty value: nothing by default.
    fn empty(&self, _ui: &mut Ui<'_>) {}

    /// What stands in the content's place before anything is asked:
    /// nothing by default.
    fn idle(&self, _ui: &mut Ui<'_>) {}
}

/// A plain function as a [`RequestView`] ([`Request::with`]).
pub struct ViewFn<T>(fn(&mut Ui<'_>, &T));

impl<T> Clone for ViewFn<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ViewFn<T> {}

impl<T> PartialEq for ViewFn<T> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.0, other.0)
    }
}

impl<T> fmt::Debug for ViewFn<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ViewFn")
            .field(&(self.0 as *const ()))
            .finish()
    }
}

impl<T: 'static> RequestView<T> for ViewFn<T> {
    fn view(&self, ui: &mut Ui<'_>, value: &T) {
        (self.0)(ui, value);
    }
}

/// What stands in the content's place while the first answer is awaited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Loading {
    /// A spinner, after 300 ms.
    #[default]
    Spinner,
    /// Skeleton rows, after 300 ms ([`Skeleton::rows`]).
    Rows(u8),
}

/// Where a [`Request`]'s status line stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StatusAt {
    /// Below the content.
    #[default]
    Below,
    /// Above it.
    Above,
    /// Nowhere: the app says it in its own way.
    Hidden,
}

kui_core::state! {
    /// The request a press on Retry started, with the state and the
    /// remote cell it was started on: its spinner shows at once and its
    /// key looks blocked while that very request is pending. A number,
    /// not a flag, so it never needs clearing; with its state and cell, so
    /// a presenter given another remote, or a state put in the place of a
    /// removed one (whose cell may take the removed cell's source id),
    /// never takes that one's request for the press; with the cell's edit
    /// count after its start, so a request begun again under the same
    /// number (an app's new `Call` on the cell numbers from 1 again) is not
    /// it. An edit of the cell by the app while the request is pending ends
    /// the press's hold on it: the key stops looking blocked, a press runs
    /// the app's action again, and the spinner's delay is 300 ms again,
    /// though the spinner the press showed stays (a wait's delay only
    /// shortens while it lasts).
    struct Pressed {
        req: Local<Option<Started>>,
    }
}

/// A request, by the state and the remote cell it was started on, its
/// number, and the cell's edit count after its start: a `Call` makes no
/// edit that leaves its request pending (a busy check reads without one; a
/// superseding start and a cancel end it), so the count holds until the
/// request ends, and a later start is a later edit.
type Started = (ErasedStateId, u32, ReqId, u32);

/// A press on Retry: the app's action, then the request it started,
/// remembered. A press while that request is pending does nothing.
struct Retry<S, T, E, A> {
    app: A,
    remote: Lens<S, Local<Remote<T, E>>>,
    pressed: StateId<Pressed>,
}

impl<S, T, E, A: Copy> Clone for Retry<S, T, E, A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, T, E, A: Copy> Copy for Retry<S, T, E, A> {}

impl<S, T, E, A: PartialEq> PartialEq for Retry<S, T, E, A> {
    fn eq(&self, other: &Self) -> bool {
        self.app == other.app && self.remote == other.remote && self.pressed == other.pressed
    }
}

impl<S, T, E, A> Retry<S, T, E, A>
where
    S: State,
    T: Send + 'static,
    E: Send + 'static,
{
    /// The remote's pending request, read untracked.
    fn pending(&self, lease: &Lease<'_>) -> Option<Started> {
        let state = lease.state(self.remote.state())?;
        let cell = self.remote.get(state);
        let req = cell.get(lease).pending()?;
        let begun = cell.revision(lease);
        Some((self.remote.state().erased(), cell.src(), req, begun))
    }

    /// A press: nothing while the request it started is still pending,
    /// else the app's action through `run`, and the request it started
    /// remembered. Only a request it started: an action that starts none
    /// (a `try_start` refused as busy) leaves the pending request as it
    /// was, and that one is not the press's. An action's own edit of the
    /// cell that leaves the request pending counts as a start.
    fn press(&self, lease: &mut Lease<'_>, run: impl FnOnce(&A, &mut Lease<'_>)) {
        let pressed = lease.state(self.pressed).and_then(|p| *p.req.get(lease));
        let before = self.pending(lease);
        if before.is_some_and(|now| Some(now) == pressed) {
            return;
        }
        run(&self.app, lease);
        if let Some(now) = self.pending(lease).filter(|&now| Some(now) != before) {
            let _ = lease.update(self.pressed, |p, marks| p.req.set(marks, Some(now)));
        }
    }
}

impl<S, T, E, A> Click for Retry<S, T, E, A>
where
    S: State,
    T: Send + 'static,
    E: Send + 'static,
    A: Click,
{
    fn click(&self, lease: &mut Lease<'_>) {
        self.press(lease, |app, lease| app.click(lease));
    }

    /// From the key's node, as a key runs its action, so an action that
    /// acts on where it was run (a dialog's or a pop-up's guard) sees it.
    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId) {
        self.press(lease, |app, lease| app.click_from(lease, node));
    }
}

/// A request's value, or what stands in its place while there is none, and
/// one status line.
///
/// It reads a [`Remote`] cell through a lens and shows its value with a
/// [`RequestView`]: an ordinary component, so the remote is read in **its**
/// Build, and the view that names it is not built again when the request
/// moves. A refresh with an equal value costs the frame of each change one
/// Build (this one; the content's equal parts are skipped) and at most two
/// Paints (the status line and its spinner), nothing laid out and nothing
/// mounted.
///
/// **With a value**, the value is shown whole, under one key in every
/// state, so it keeps its scroll, its focus and its text; one status line
/// tells the rest, the first that applies: the service has stopped, the
/// server is offline (for a second), the last refresh failed (with Retry),
/// the link is reconnecting (for a second), or when the value was loaded
/// ([`Self::updated`]). A spinner at its end shows a pending request after
/// 300 ms. The line has one height, the theme's key's, below the content
/// by default ([`Self::status`]).
///
/// **With none**, its place holds the app's idle view before anything is
/// asked, a loading figure while the first answer is awaited
/// ([`Self::loading`]), or a block: the error (its reason and Retry), the
/// offline block (at once: waiting is pointless to hide), or the stopped
/// block. A request that retries a failure keeps its block, so a failing
/// request that retries by itself never flashes.
///
/// **For reads, not writes.** A Retry after a payment or a delete needs the
/// app's own question: a dropped link leaves its outcome unknown. The
/// presenter never starts a request: Retry runs the app's action, and the
/// app's own handler reloads when the link comes back. Read the remote of
/// a service that may stop with kui-tokio's `Call::start_or_fail`, so that
/// Retry fails at once and says so, and give its server a time-out
/// (`Serve::timeout`): a request with none waits for ever.
///
/// kui-proofs' `controls_gallery` shows one with a scripted server.
///
/// ```
/// use std::sync::Arc;
///
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, Marks, StateId};
/// use kui_core::remote::{Reach, Remote};
/// use kui_text::StyleId;
/// use kui_widgets::{Label, Lay, Loading, Request, RequestView, Text, Ui};
///
/// kui_core::state! {
///     struct Inbox {
///         messages: Local<Remote<Vec<Arc<str>>, String>>,
///         link: Local<Reach>,
///         updated_at: Local<String>,
///     }
/// }
///
/// fn reload(_: &mut Inbox, _: &mut Marks) {}
///
/// #[derive(PartialEq)]
/// struct Messages {
///     style: StyleId,
/// }
///
/// impl RequestView<Vec<Arc<str>>> for Messages {
///     fn view(&self, ui: &mut Ui<'_>, messages: &Vec<Arc<str>>) {
///         ui.column().show(|ui| {
///             for (at, message) in messages.iter().enumerate() {
///                 let text = Text::shared(Arc::clone(message));
///                 ui.add(Label::text(text, self.style).key(at as u64));
///             }
///         });
///     }
///
///     fn is_empty(&self, messages: &Vec<Arc<str>>) -> bool {
///         messages.is_empty()
///     }
/// }
///
/// fn view(ui: &mut Ui<'_>, st: StateId<Inbox>, style: StyleId) {
///     ui.add(
///         Request::of(Inbox::messages(st), Messages { style }, style)
///             .retry(Action::on(st, reload))
///             .reach(Inbox::link(st))
///             .updated(Inbox::updated_at(st))
///             .loading(Loading::Rows(6)),
///     );
/// }
/// # let _ = view;
/// ```
pub struct Request<S, T, E, V, A = (), R = (), U = ()> {
    remote: Lens<S, Local<Remote<T, E>>>,
    view: V,
    style: StyleId,
    title: StyleId,
    retry: A,
    reach: R,
    updated: U,
    loading: Loading,
    status: StatusAt,
    words: &'static RequestWords,
    describe: Describe<E>,
}

impl<S, T, E, V: PartialEq, A: PartialEq, R: PartialEq, U: PartialEq> PartialEq
    for Request<S, T, E, V, A, R, U>
{
    fn eq(&self, other: &Self) -> bool {
        self.remote == other.remote
            && self.view == other.view
            && self.style == other.style
            && self.title == other.title
            && self.retry == other.retry
            && self.reach == other.reach
            && self.updated == other.updated
            && self.loading == other.loading
            && self.status == other.status
            && (std::ptr::eq(self.words, other.words) || self.words == other.words)
            && std::ptr::fn_addr_eq(self.describe, other.describe)
    }
}

impl<S, T, E, V> Request<S, T, E, V>
where
    S: State,
    E: fmt::Display,
{
    /// The value of `remote`, shown by `view`, its words in `style`: no
    /// Retry, a server always live, no time, a spinner while loading, the
    /// status line below.
    ///
    /// The status line draws one line in `style`, as tall as a key in it:
    /// give a style of one line ([`kui_text::TextStyle::single_line`]), or
    /// a long reason may wrap past the line onto the content.
    ///
    /// Failures are worded by [`Failure`]'s own `Display` unless
    /// [`Self::describe`] words them, so `E` is `Display` here, even for a
    /// presenter that then gives its own words.
    #[must_use]
    pub fn of(remote: Lens<S, Local<Remote<T, E>>>, view: V, style: StyleId) -> Self {
        Self {
            remote,
            view,
            style,
            title: style,
            retry: (),
            reach: (),
            updated: (),
            loading: Loading::Spinner,
            status: StatusAt::Below,
            words: &ENGLISH,
            describe: failure_words::<E>,
        }
    }
}

impl<S, T, E> Request<S, T, E, ViewFn<T>>
where
    S: State,
    E: fmt::Display,
{
    /// [`Self::of`], shown by a plain function: for a small view.
    #[must_use]
    pub fn with(
        remote: Lens<S, Local<Remote<T, E>>>,
        view: fn(&mut Ui<'_>, &T),
        style: StyleId,
    ) -> Self {
        Self::of(remote, ViewFn(view), style)
    }
}

impl<S, T, E, V, A, R, U> Request<S, T, E, V, A, R, U> {
    /// With Retry, which runs `on_retry`: the app's reload.
    #[must_use]
    pub fn retry<B: Click>(self, on_retry: B) -> Request<S, T, E, V, B, R, U> {
        Request {
            remote: self.remote,
            view: self.view,
            style: self.style,
            title: self.title,
            retry: on_retry,
            reach: self.reach,
            updated: self.updated,
            loading: self.loading,
            status: self.status,
            words: self.words,
            describe: self.describe,
        }
    }

    /// With its server's reach from `reach`: the link's own state cell.
    #[must_use]
    pub fn reach<Q: ReachSource>(self, reach: Q) -> Request<S, T, E, V, A, Q, U> {
        Request {
            remote: self.remote,
            view: self.view,
            style: self.style,
            title: self.title,
            retry: self.retry,
            reach,
            updated: self.updated,
            loading: self.loading,
            status: self.status,
            words: self.words,
            describe: self.describe,
        }
    }

    /// With the time its value was loaded from `updated`: a text cell the
    /// app's reply handler sets, already formatted ("12:04").
    #[must_use]
    pub fn updated<W: UpdatedSource>(self, updated: W) -> Request<S, T, E, V, A, R, W> {
        Request {
            remote: self.remote,
            view: self.view,
            style: self.style,
            title: self.title,
            retry: self.retry,
            reach: self.reach,
            updated,
            loading: self.loading,
            status: self.status,
            words: self.words,
            describe: self.describe,
        }
    }

    /// With `loading` in the content's place while the first answer is
    /// awaited.
    #[must_use]
    pub const fn loading(mut self, loading: Loading) -> Self {
        self.loading = loading;
        self
    }

    /// With its status line at `at`.
    #[must_use]
    pub const fn status(mut self, at: StatusAt) -> Self {
        self.status = at;
        self
    }

    /// With its blocks' titles in `style`.
    #[must_use]
    pub const fn title(mut self, style: StyleId) -> Self {
        self.title = style;
        self
    }

    /// In `words`.
    #[must_use]
    pub const fn words(mut self, words: &'static RequestWords) -> Self {
        self.words = words;
        self
    }

    /// With its failures worded by `describe` (in place of [`Failure`]'s
    /// `Display`, which [`Self::of`] and [`Self::with`] still ask of `E`).
    #[must_use]
    pub const fn describe(mut self, describe: Describe<E>) -> Self {
        self.describe = describe;
        self
    }
}

impl<S, T, E, V, A, R, U> Component for Request<S, T, E, V, A, R, U>
where
    S: State,
    T: Send + 'static,
    E: Send + 'static,
    V: RequestView<T>,
    A: Click,
    R: ReachSource,
    U: UpdatedSource,
{
    /// A Request owns its press's state only when it has the app's
    /// action: with `()` it shows no Retry key, so nothing is pressed.
    const OWNS: bool = A::HAS_ACTION;

    fn own(&self, cx: &mut OwnCx<'_>) {
        let _ = cx.state(|s| Pressed { req: s.local(None) });
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let cell = ui.field(self.remote);
        let (state, src) = (self.remote.state().erased(), cell.src());
        let remote = ui.read(cell);
        let begun = ui.revision(cell);
        // No Retry key without the app's action: `()` is the default.
        let retry = A::HAS_ACTION.then(|| Retry {
            app: self.retry,
            remote: self.remote,
            pressed: ui.own::<Pressed>(),
        });
        // The request a press on Retry started: its spinner at once.
        let by_press = retry.and_then(|retry| *ui.read(&ui.state(retry.pressed).req));
        let answering = remote
            .pending()
            .is_some_and(|req| by_press == Some((state, src, req, begun)));
        let after = if answering {
            Duration::ZERO
        } else {
            SHOW_AFTER
        };
        // Turned on by the remote itself, per place: see `Pending`.
        let spinner = Spinner::new().after(after);
        ui.column().stretch().show(|ui| {
            if self.status == StatusAt::Above {
                self.status_line(ui, remote, retry, answering, spinner.clone());
            }
            ui.stack().flex(1).show(|ui| match remote.value() {
                Some(value) if self.view.is_empty(value) => {
                    ui.keyed(EMPTY, |ui| self.view.empty(ui));
                }
                Some(value) => ui.keyed(CONTENT, |ui| self.view.view(ui, value)),
                None => ui.keyed(BLOCK, |ui| {
                    self.block(ui, remote, retry, answering, spinner.clone());
                }),
            });
            if self.status == StatusAt::Below {
                self.status_line(ui, remote, retry, answering, spinner);
            }
        });
    }
}

impl<S, T, E, V, A, R, U> Request<S, T, E, V, A, R, U>
where
    S: State,
    T: Send + 'static,
    E: Send + 'static,
    V: RequestView<T>,
    A: Click,
    R: ReachSource,
    U: UpdatedSource,
{
    /// Its words drawn from its cells: the status line, or a block's
    /// reason.
    const fn words_of(&self, says: Says) -> StatusLine<S, T, E, R, U> {
        StatusLine {
            says,
            remote: self.remote,
            reach: self.reach,
            updated: self.updated,
            style: self.style,
            words: self.words,
            describe: self.describe,
        }
    }

    /// The status line: its text, Retry while a shown value's refresh has
    /// failed (on every line, the offline and stopped ones too: they are
    /// told in Paint), and a spinner for any pending request. Nothing
    /// while there is no value: the block says it.
    fn status_line(
        &self,
        ui: &mut Ui<'_>,
        remote: &Remote<T, E>,
        retry: Option<Retry<S, T, E, A>>,
        answering: bool,
        spinner: Spinner,
    ) {
        let failed = remote.error().is_some() || remote.retrying().is_some();
        // One height, the theme's key's: the status line measures to it.
        ui.row().gap(GAP).center().show(|ui| {
            ui.add(self.words_of(Says::Line).flex(1));
            if let Some(retry) = retry.filter(|_| failed && remote.value().is_some()) {
                ui.add(Button::labeled(self.words.retry, self.style, retry).blocked(answering));
            }
            ui.add(spinner.active_when(Pending(self.remote, true)));
        });
    }

    /// What stands in the content's place while there is no value: the
    /// app's idle view, a loading figure, or a block ([`Block`]).
    fn block(
        &self,
        ui: &mut Ui<'_>,
        remote: &Remote<T, E>,
        retry: Option<Retry<S, T, E, A>>,
        answering: bool,
        spinner: Spinner,
    ) {
        // Idle reads no reach: nothing it says changes with it.
        let reach = match remote {
            Remote::Idle => Reach::Live,
            _ => self.reach.reach_in_build(ui),
        };
        let words = self.words;
        let block = Block::of(remote, reach);
        let (glyph, title) = match block {
            Block::Idle => {
                self.view.idle(ui);
                return;
            }
            Block::Loading => {
                self.loading_figure(ui, spinner);
                return;
            }
            Block::Failed => (Glyph::Error, words.could_not_load),
            Block::Offline => (Glyph::Warning, words.offline_title),
            Block::Stopped => (Glyph::Error, words.stopped_title),
        };
        let failed = remote.error().is_some() || remote.retrying().is_some();
        let mut view = EmptyView::new(glyph, title, self.title);
        if block == Block::Offline {
            view = view.text(words.offline_text, self.style);
        }
        // The failure's words, drawn from the remote in Measure and Paint:
        // a retry that keeps its failure allocates nothing here.
        let reason = (failed && block != Block::Offline).then_some(|ui: &mut Ui<'_>| {
            ui.add(self.words_of(Says::Reason));
        });
        match retry.filter(|_| failed) {
            Some(retry) => {
                let retry = view.action(words.retry, self.style, retry);
                retry.parts(
                    ui,
                    answering,
                    reason,
                    Some(|ui: &mut Ui<'_>| {
                        ui.add(spinner.active_when(Pending(self.remote, false)));
                    }),
                );
            }
            None => view.parts(ui, (), reason, None::<fn(&mut Ui<'_>)>),
        }
    }

    /// A loading figure in the content's place.
    fn loading_figure(&self, ui: &mut Ui<'_>, spinner: Spinner) {
        match self.loading {
            Loading::Spinner => {
                ui.align(Align2::CENTER_CENTER).show(|ui| {
                    let spinner = spinner.size(LOADING_SIZE);
                    ui.add(spinner.active_when(Pending(self.remote, false)));
                });
            }
            Loading::Rows(rows) => {
                ui.add(Skeleton::rows(rows));
            }
        }
    }
}
