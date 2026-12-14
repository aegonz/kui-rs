//! File open and save panels, as sheets (host-seam note §4 (e)).
//!
//! A panel request is a main job. The process executor shows its panel as
//! a sheet on the asking window, or free-standing for a request from a
//! handle (no window), and keeps it in **the live-sheet table**
//! ([`Sheets`]): one entry per panel showing, with its window (or none),
//! its ticket, the panel and the job, whose sink waits for the answer.
//!
//! - **The completion answers only if its entry is still in the table,**
//!   and takes it out: the picks, or an empty answer for the user's Cancel.
//! - **A window that closes, or the run that ends,** takes its entries out
//!   first and answers each `Lost`, then ends each panel (`cancel:`).
//!   Ending a panel runs its completion as a user's Cancel; with its entry
//!   gone, the completion answers nothing, so the requester reads `Lost`,
//!   not "nothing picked". At exit the loop has stopped and a completion
//!   may never run; the table has already answered.
//! - **A cancel** (the requester's call superseded, cancelled or dropped)
//!   takes its entry out unanswered and ends the panel. It is marked to
//!   wake the executor (`Cancel`'s `wakes`), so a panel closes as soon as
//!   its requester gives up.
//! - **One sheet per window:** a second request while one shows answers
//!   `Busy`. Free-standing panels are not limited.
//! - **Nothing unwinds into AppKit:** a completion runs inside AppKit's
//!   block, and its answer converts the reply (`FromReply`), so it answers
//!   inside `catch_unwind`; so does every answer and end at a close.
//!
//! The AppKit side ([`AppKitPanels`]) makes `NSOpenPanel` and `NSSavePanel`
//! and shows them with `beginSheetModalForWindow:completionHandler:` or
//! `beginWithCompletionHandler:`. The types are `UTType`s, made at run time
//! from a type identifier or a filename extension (the class is looked up
//! by name and its framework linked by hand: its binding package is not in
//! `Cargo.lock`, host-seam note decision 9).
//!
//! The first panel of a run costs the main thread AppKit's load of the
//! panel service, tens to hundreds of milliseconds: rule 3's named
//! exception (host-seam note §3.1). Each show's main-thread time is kept
//! for the window check's record ([`panel_show_times`], the first one
//! apart) and logged at debug; so is how each panel was ended
//! ([`panel_ends`]).

use std::cell::RefCell;
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use kui_types::host::{HostError, HostJob, HostReply, HostRequest, Ticket};

use crate::app::host_seam::{MainWindow, drop_payload};
use crate::input::FocusLossCause;

/// The main thread's time to make and show a panel, in microseconds, for
/// the window check's record (host-seam note §4 (e)); 0 until a panel has
/// shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelShowTimes {
    /// The process's first panel: AppKit loads the panel service for it,
    /// rule 3's named exception (§3.1).
    pub first_us: u64,
    /// The latest panel.
    pub latest_us: u64,
}

/// The first show's time, in µs (0: none yet).
static FIRST_SHOW_US: AtomicU64 = AtomicU64::new(0);
/// The latest show's time, in µs (0: none yet).
static LATEST_SHOW_US: AtomicU64 = AtomicU64::new(0);

/// The panels' main-thread times so far ([`PanelShowTimes`]): two relaxed
/// loads.
#[must_use]
pub fn panel_show_times() -> PanelShowTimes {
    PanelShowTimes {
        first_us: FIRST_SHOW_US.load(Ordering::Relaxed),
        latest_us: LATEST_SHOW_US.load(Ordering::Relaxed),
    }
}

/// Keep a show's time: the first one apart. At least 1, so 0 stays
/// "none yet". Returns whether it was the process's first.
fn keep_show_time(micros: u64) -> bool {
    let micros = micros.max(1);
    let first = FIRST_SHOW_US
        .compare_exchange(0, micros, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok();
    LATEST_SHOW_US.store(micros, Ordering::Relaxed);
    first
}

/// How the live-sheet table's panels were ended, for the window check's
/// record (host-seam note §4 (e), risk 5).
///
/// Counts since the process started, read from any thread. Each end is
/// rare (a close, a cancel), so each count is a relaxed add off every
/// frame path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelEnds {
    /// Sheets a window's close answered `Lost` and ended before the window
    /// hid (`ProcessExecutor::end_sheets` while the close had not begun).
    pub at_close: u64,
    /// Sheets `end_sheets` answered and ended only once the window had
    /// hidden for its close: the end came after the hide.
    pub after_hide: u64,
    /// Sheets a window's removal answered `Lost` and ended: no close had
    /// (`ProcessExecutor::remove`'s backstop).
    pub at_removal: u64,
    /// Panels the table ended: a cancel, a close, a removal, the stop.
    pub ended: u64,
    /// Ended panels whose completion has run since (it answers nothing).
    /// `ended - settled` panels have had no completion yet: one that stays
    /// is likely a sheet nobody waits for. A completion that ran does not
    /// prove the sheet left AppKit: AppKit may run it with the sheet still
    /// on screen, or still queued (`queued_left` then counts it).
    pub settled: u64,
    /// Sheets an end found queued behind another sheet (begun, not yet
    /// shown).
    pub queued: u64,
    /// Of those, the ones `cancel:` left queued, which the end then ended
    /// with `endSheet:returnCode:` and `orderOut:`.
    pub queued_left: u64,
}

static AT_CLOSE: AtomicU64 = AtomicU64::new(0);
static AFTER_HIDE: AtomicU64 = AtomicU64::new(0);
static AT_REMOVAL: AtomicU64 = AtomicU64::new(0);
static ENDED: AtomicU64 = AtomicU64::new(0);
static SETTLED: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "macos")]
static QUEUED: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "macos")]
static QUEUED_LEFT: AtomicU64 = AtomicU64::new(0);

/// The table's ends so far ([`PanelEnds`]): relaxed loads.
#[must_use]
pub fn panel_ends() -> PanelEnds {
    #[cfg(target_os = "macos")]
    let (queued, queued_left) = (
        QUEUED.load(Ordering::Relaxed),
        QUEUED_LEFT.load(Ordering::Relaxed),
    );
    #[cfg(not(target_os = "macos"))]
    let (queued, queued_left) = (0, 0);
    PanelEnds {
        at_close: AT_CLOSE.load(Ordering::Relaxed),
        after_hide: AFTER_HIDE.load(Ordering::Relaxed),
        at_removal: AT_REMOVAL.load(Ordering::Relaxed),
        ended: ENDED.load(Ordering::Relaxed),
        settled: SETTLED.load(Ordering::Relaxed),
        queued,
        queued_left,
    }
}

/// A window's losses and gains of key focus, as the process executor saw
/// them (`ProcessExecutor::tag_focus_loss`), for the window check's record.
///
/// A loss is tagged to the window's own sheet, or with any other cause; the
/// host sends one itself as a window's last sheet leaves with key
/// elsewhere; the check waits for a gain before its first sheet. Counts
/// since the process started, read from any thread: a relaxed add on each
/// loss or gain of key, off every frame path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FocusLosses {
    /// Tagged `OwnSheet`: the window's sheet was in the table.
    pub own_sheet: u64,
    /// Any other cause (`Elsewhere`).
    pub other: u64,
    /// Gains of key (`WindowFocusGained`).
    pub gained: u64,
    /// Sent by the host (`MainWindow::send_focus_lost`), in neither count
    /// above: the window's last sheet left with key elsewhere.
    pub sent: u64,
}

static LOST_TO_SHEET: AtomicU64 = AtomicU64::new(0);
static LOST_OTHER: AtomicU64 = AtomicU64::new(0);
static GAINED: AtomicU64 = AtomicU64::new(0);
static LOST_SENT: AtomicU64 = AtomicU64::new(0);

/// The losses tagged and sent and the gains of key so far
/// ([`FocusLosses`]): relaxed loads.
#[must_use]
pub fn focus_losses() -> FocusLosses {
    FocusLosses {
        own_sheet: LOST_TO_SHEET.load(Ordering::Relaxed),
        other: LOST_OTHER.load(Ordering::Relaxed),
        gained: GAINED.load(Ordering::Relaxed),
        sent: LOST_SENT.load(Ordering::Relaxed),
    }
}

static SHEET_KEY_TRACE: OnceLock<bool> = OnceLock::new();

/// Whether the sheet-key trace is on: `KUI_TRACE_SHEET_KEY` set, read
/// once. It writes one stderr line per step of a sheet's hold on key (made,
/// entered, begun, taken out, where key is as it leaves, the loss sent for
/// it; a window's focus change and its tag), in the order they ran on the
/// main thread, for a window run's record. Off by default: a load per step.
/// On, a panel's show time counts the lines written inside its show.
#[doc(hidden)]
#[inline]
pub fn sheet_key_trace_on() -> bool {
    *SHEET_KEY_TRACE.get_or_init(|| std::env::var_os("KUI_TRACE_SHEET_KEY").is_some())
}

/// One sheet-key trace line ([`sheet_key_trace_on`]): the wall clock in
/// milliseconds (to line up with a check's record), then `what`. A line
/// stderr refuses is lost: the trace runs inside AppKit's calls, where a
/// panic must not start.
#[doc(hidden)]
#[cold]
#[inline(never)]
pub fn sheet_key_trace(what: std::fmt::Arguments<'_>) {
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let line = format!("kui-sheet-key unix_ms={unix_ms} {what}\n");
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// Count a gain of key the executor saw.
pub(crate) fn count_focus_gain() {
    add(&GAINED, 1);
}

/// Count a loss of key the executor tagged with `cause`.
pub(crate) fn count_focus_loss(cause: FocusLossCause) {
    let count = match cause {
        FocusLossCause::OwnSheet => &LOST_TO_SHEET,
        FocusLossCause::OwnPanel | FocusLossCause::Elsewhere => &LOST_OTHER,
    };
    add(count, 1);
}

/// Count `n` sheets a window's close ended: before it hid, or (`hidden`)
/// after.
pub(crate) fn count_close(n: usize, hidden: bool) {
    let count = if hidden { &AFTER_HIDE } else { &AT_CLOSE };
    add(count, n);
}

/// Count `n` sheets a window's removal ended.
pub(crate) fn count_removal(n: usize) {
    add(&AT_REMOVAL, n);
}

fn add(count: &AtomicU64, n: usize) {
    if n > 0 {
        count.fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
    }
}

/// How a panel ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The user picked these: an open panel's picks, or a save panel's one
    /// path.
    Picked(Vec<PathBuf>),
    /// The user cancelled, or the panel was ended.
    Cancelled,
    /// The panel could not show: the OS's response.
    Failed(i64),
}

/// Runs once, on the main thread, with how its panel ended.
pub(crate) type Done = Box<dyn FnOnce(Outcome)>;

/// A panel made for a request.
pub(crate) trait Panel {
    /// Show it. `done` runs once: when the user closes it, when it is
    /// ended, or when it cannot show (maybe inside this call).
    fn begin(&self, done: Done);
    /// End it as the user's Cancel would: its `done` runs, if it has not.
    fn end(&self);
    /// Whether key focus is away from the window this sheet shows on, from
    /// the sheet and from the sheets on it: asked as the sheet leaves the
    /// table ([`left`]), before a cancel ends it. `false` for a
    /// free-standing panel, and by default.
    fn key_elsewhere(&self) -> bool {
        false
    }
}

/// What makes panels: AppKit's in an app, a stand-in in tests.
pub(crate) trait Panels {
    /// The panel `request` asks for, set up and not yet shown: a sheet on
    /// `parent`'s window, or free-standing when `parent` is `None`.
    ///
    /// # Errors
    ///
    /// `NoWindow` when the parent's window has gone, its close has begun
    /// ([`MainWindow::closing`], even while the app is hidden), or it is
    /// out of sight for any other reason than a minimize or the app's
    /// hiding; `Invalid` for a type that names no file type; `Unsupported`
    /// where there are no panels. (`Busy` is the table's, not the maker's.)
    fn make(
        &self,
        request: &HostRequest,
        parent: Option<&dyn MainWindow>,
    ) -> Result<Rc<dyn Panel>, HostError>;
}

/// No panels here: every panel request answers `Unsupported`.
pub(crate) struct NoPanels;

impl Panels for NoPanels {
    fn make(
        &self,
        _: &HostRequest,
        _: Option<&dyn MainWindow>,
    ) -> Result<Rc<dyn Panel>, HostError> {
        Err(HostError::Unsupported)
    }
}

/// A panel showing: one entry of the live-sheet table.
struct Live {
    /// The asking window's host id; `None` for a free-standing panel.
    window: Option<u64>,
    /// The asking window, which the table does not keep alive; `None` for
    /// a free-standing panel.
    parent: Option<Weak<dyn MainWindow>>,
    ticket: Ticket,
    panel: Rc<dyn Panel>,
    /// Its sink waits for the answer; dropped unanswered, it answers
    /// `Lost`.
    job: HostJob,
}

/// The live-sheet table (host-seam note §4 (e)), in the process executor's
/// state: main thread only. No borrow of it is held while a panel shows,
/// ends or answers, so a completion that runs inside any of them finds the
/// table free.
pub(crate) struct Sheets {
    live: RefCell<Vec<Live>>,
    panels: Box<dyn Panels>,
}

impl Sheets {
    /// A table with nothing showing, whose panels `panels` makes.
    pub(crate) fn new(panels: Box<dyn Panels>) -> Rc<Self> {
        Rc::new(Self {
            live: RefCell::new(Vec::new()),
            panels,
        })
    }

    /// Show `job`'s panel (an open or a save panel), on `parent` (the
    /// asking window, found by the executor) or free-standing. The
    /// request's own check comes first; a window already showing a sheet
    /// answers `Busy`; a panel that cannot be made answers why. Its answer
    /// comes from its completion ([`Self::finish`]), or `Lost` from a
    /// close.
    pub(crate) fn show(self: &Rc<Self>, job: HostJob, parent: Option<&Rc<dyn MainWindow>>) {
        if let Err(error) = job.request.check() {
            super::answer(job, Err(error));
            return;
        }
        if job.window.is_some_and(|window| self.shows_on(window)) {
            super::answer(job, Err(HostError::Busy));
            return;
        }
        let started = Instant::now();
        if sheet_key_trace_on() {
            sheet_key_trace(format_args!("make window={:?}", job.window));
        }
        let panel = match self.panels.make(&job.request, parent.map(Rc::as_ref)) {
            Ok(panel) => panel,
            Err(error) => {
                super::answer(job, Err(error));
                return;
            }
        };
        let ticket = job.ticket;
        // In the table before it shows: a completion that runs inside the
        // show (a panel that cannot show) finds its entry; so does the
        // parent's loss of key, which winit delivers inside the show when
        // AppKit sends it there (the executor's pass is not inside winit's
        // handler, so nothing queues it).
        if sheet_key_trace_on() {
            sheet_key_trace(format_args!("enter window={:?} {ticket:?}", job.window));
        }
        self.live.borrow_mut().push(Live {
            window: job.window,
            parent: parent.map(Rc::downgrade),
            ticket,
            panel: Rc::clone(&panel),
            job,
        });
        let table = Rc::downgrade(self);
        let done: Done = Box::new(move |outcome| {
            if let Some(table) = table.upgrade() {
                table.finish(ticket, outcome);
            }
        });
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| panel.begin(done))) {
            // It never showed: its entry answers `Lost` as it drops. Counted
            // as ended, so a completion that runs anyway settles it.
            drop(self.take(ticket));
            add(&ENDED, 1);
            drop_payload(payload);
            tracing::error!(?ticket, "a panel's show panicked; it answered Lost");
            return;
        }
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        if sheet_key_trace_on() {
            sheet_key_trace(format_args!("begun {ticket:?} us={micros}"));
        }
        let first = keep_show_time(micros);
        tracing::debug!(?ticket, first, micros, "a panel showed");
    }

    /// A panel's completion: answer its job from `outcome`, if its entry
    /// is still in the table (taken out here); otherwise it was cancelled
    /// or ended by a close, which answered for it, and this answers
    /// nothing. It runs inside AppKit's block, so nothing unwinds out of
    /// it: a panicking answer (its reply's conversion) is caught and logged,
    /// and the requester reads `Lost` (the conversion's own guard).
    pub(crate) fn finish(&self, ticket: Ticket, outcome: Outcome) {
        guarded("a panel's completion", || {
            let Some(Live {
                parent, job, panel, ..
            }) = self.take(ticket)
            else {
                add(&SETTLED, 1);
                return;
            };
            // Where key is, read first, as AppKit's block finds it.
            let away_from = away(parent.as_ref(), &*panel);
            guarded("a panel's answer", || {
                let result = reply(&job.request, outcome);
                super::answer(job, result);
            });
            drop(panel);
            left(away_from);
        });
    }

    /// A cancel of `ticket`: when its panel shows, take its entry out
    /// unanswered (its requester has gone) and end the panel, whose
    /// completion then finds nothing. Returns whether `ticket` was showing.
    pub(crate) fn cancel(&self, ticket: Ticket) -> bool {
        let Some(Live {
            parent,
            mut job,
            panel,
            ..
        }) = self.take(ticket)
        else {
            return false;
        };
        job.forget();
        drop(job);
        add(&ENDED, 1);
        // Both before the end. After it, AppKit is moving key off the sheet,
        // so a read would be too late; and if the end gives the window key,
        // that gain must come after the loss sent here, never before it.
        guarded("a cancelled sheet's leaving", || {
            left(away(parent.as_ref(), &*panel));
        });
        guarded("a cancelled panel's end", || panel.end());
        true
    }

    /// Window `window` closes: answer its panels `Lost`, then end them.
    /// Returns how many it ended.
    pub(crate) fn end_window(&self, window: u64) -> usize {
        self.end_where(|live| live.window == Some(window))
    }

    /// The run ends: answer every panel `Lost`, then end each.
    pub(crate) fn end_all(&self) -> usize {
        self.end_where(|_| true)
    }

    /// How many panels show (tests, and the sheet-key trace).
    pub(crate) fn len(&self) -> usize {
        self.live.borrow().len()
    }

    /// Whether the table holds a sheet for `window`: from before it is
    /// begun (shown, or queued behind a sheet going) until its completion
    /// runs, or its cancel or a close takes it out.
    pub(crate) fn shows_on(&self, window: u64) -> bool {
        self.live
            .borrow()
            .iter()
            .any(|live| live.window == Some(window))
    }

    /// The entry of `ticket`, out of the table, the borrow released.
    fn take(&self, ticket: Ticket) -> Option<Live> {
        let entry = {
            let mut live = self.live.borrow_mut();
            let at = live.iter().position(|entry| entry.ticket == ticket)?;
            live.remove(at)
        };
        if sheet_key_trace_on() {
            sheet_key_trace(format_args!("take {ticket:?}"));
        }
        Some(entry)
    }

    /// Take out every entry `ends` picks; answer each `Lost`, then end
    /// each panel, all past the borrow: an answer first, so a completion
    /// the end runs finds nothing.
    fn end_where(&self, ends: impl Fn(&Live) -> bool) -> usize {
        let ended: Vec<Live> = {
            let mut live = self.live.borrow_mut();
            if !live.iter().any(&ends) {
                return 0;
            }
            let (ended, kept) = std::mem::take(&mut *live).into_iter().partition(&ends);
            *live = kept;
            ended
        };
        let count = ended.len();
        if sheet_key_trace_on() {
            sheet_key_trace(format_args!("end n={count}"));
        }
        let mut panels = Vec::with_capacity(count);
        for Live { job, panel, .. } in ended {
            guarded("a closed panel's answer", || {
                super::answer(job, Err(HostError::Lost));
            });
            panels.push(panel);
        }
        add(&ENDED, count);
        for panel in panels {
            guarded("a closed panel's end", || panel.end());
        }
        count
    }
}

impl Drop for Sheets {
    /// The executor has gone: its panels answer `Lost` and end.
    fn drop(&mut self) {
        self.end_all();
    }
}

/// The reply a panel's outcome gives its request: the picks (empty, or
/// `None`, for a Cancel), or `Os` for a panel that could not show.
fn reply(request: &HostRequest, outcome: Outcome) -> Result<HostReply, HostError> {
    let open = match request {
        HostRequest::OpenPanel(_) => true,
        HostRequest::SavePanel(_) => false,
        _ => return Err(HostError::Unsupported),
    };
    match outcome {
        Outcome::Picked(paths) if open => Ok(HostReply::Paths(paths)),
        Outcome::Picked(paths) => Ok(HostReply::Path(paths.into_iter().next())),
        Outcome::Cancelled if open => Ok(HostReply::Paths(Vec::new())),
        Outcome::Cancelled => Ok(HostReply::Path(None)),
        Outcome::Failed(status) => Err(HostError::Os(status)),
    }
}

/// Run `f`, catching and logging a panic in it (`what` names it): nothing
/// unwinds into AppKit or out of a close.
fn guarded(what: &'static str, f: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
        drop_payload(payload);
        tracing::error!("{what} panicked");
    }
}

/// The window of `sheet`, a sheet on `parent` (`None`: a free-standing
/// panel) leaving the table by its completion or a cancel, when key focus
/// is away from both ([`Panel::key_elsewhere`]); `None` otherwise, and once
/// the window has gone.
fn away(parent: Option<&Weak<dyn MainWindow>>, sheet: &dyn Panel) -> Option<Rc<dyn MainWindow>> {
    let parent = parent.and_then(Weak::upgrade)?;
    sheet.key_elsewhere().then_some(parent)
}

/// A sheet left the table, the window's only one (a second answers
/// `Busy`), with key focus away ([`away`]): the window's last loss of key
/// went to that sheet and none came after it (key left the app, or went
/// to another window, from the sheet). The window is sent one
/// ([`MainWindow::send_focus_lost`]), so what it kept open for its sheet
/// closes. A close sends nothing (its window goes).
fn left(away: Option<Rc<dyn MainWindow>>) {
    if let Some(window) = away {
        if sheet_key_trace_on() {
            sheet_key_trace(format_args!("sent window={}", window.cell().host_id()));
        }
        window.send_focus_lost();
        add(&LOST_SENT, 1);
    }
}

#[cfg(target_os = "macos")]
pub(crate) use appkit::AppKitPanels;

#[cfg(target_os = "macos")]
mod appkit {
    use std::cell::Cell;
    use std::ffi::{CStr, OsStr, c_char};
    use std::os::unix::ffi::OsStrExt as _;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::PathBuf;
    use std::rc::Rc;

    use kui_types::host::{HostError, HostRequest, OpenPanel, SavePanel};
    use objc2_06::MainThreadMarker;
    use objc2_06::msg_send;
    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyClass, AnyObject};
    use objc2_app_kit_03::{
        NSApplication, NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel,
        NSSavePanel, NSView, NSWindow,
    };
    use objc2_foundation_03::{NSArray, NSString, NSURL};
    use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

    use super::{Done, Outcome, Panel, Panels};
    use crate::app::host_seam::{MainWindow, drop_payload};

    // `UTType` (macOS 11), looked up by name at run time: its binding
    // package is not in `Cargo.lock` (host-seam note decision 9). The
    // link loads the framework that defines the class, whoever else links
    // it.
    #[link(name = "UniformTypeIdentifiers", kind = "framework")]
    unsafe extern "C" {}

    /// AppKit's open and save panels.
    pub(crate) struct AppKitPanels;

    impl Panels for AppKitPanels {
        fn make(
            &self,
            request: &HostRequest,
            parent: Option<&dyn MainWindow>,
        ) -> Result<Rc<dyn Panel>, HostError> {
            let mtm = MainThreadMarker::new().ok_or(HostError::Unsupported)?;
            let sheet_on = match parent {
                None => None,
                Some(parent) => {
                    let window = parent.window().ok_or(HostError::NoWindow)?;
                    let ns_window = ns_window(&window, mtm).ok_or(HostError::NoWindow)?;
                    // A sheet AppKit still shows (one this table has just
                    // ended, as it animates out, or another component's)
                    // is no refusal: AppKit queues a sheet begun while one
                    // is attached. `Busy` is the table's.
                    let takes = takes_sheet(
                        ns_window.isVisible(),
                        ns_window.isMiniaturized(),
                        NSApplication::sharedApplication(mtm).isHidden(),
                        parent.closing(),
                    );
                    if !takes {
                        return Err(HostError::NoWindow);
                    }
                    Some(ns_window)
                }
            };
            let kind = match request {
                HostRequest::OpenPanel(spec) => Kind::Open(open_panel(spec, mtm)?),
                HostRequest::SavePanel(spec) => Kind::Save(save_panel(spec, mtm)?),
                _ => return Err(HostError::Unsupported),
            };
            Ok(Rc::new(AppKitPanel { kind, sheet_on }))
        }
    }

    /// Which window holds key focus as a sheet leaves, against the window
    /// it shows on.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Holder {
        /// The window itself: it hears its own loss of key.
        Window,
        /// The sheet, or a sheet on the window or on the sheet (a save
        /// panel's "Replace?" alert): its sheets'.
        Sheet,
        /// Any other window.
        Other,
    }

    /// How many sheet parents [`holder`] climbs: a sheet on a sheet on a
    /// panel is as deep as AppKit's panels go.
    const SHEET_DEPTH: usize = 4;

    /// Which window `key` is to the sheet `sheet` on `window` ([`Holder`]):
    /// the sheet itself counts whatever its `sheetParent` reads (AppKit may
    /// detach it before its completion runs). A child window of the panel
    /// that is no sheet counts as another window.
    fn holder(key: &NSWindow, window: &NSWindow, sheet: &NSWindow) -> Holder {
        if std::ptr::eq(key, window) {
            return Holder::Window;
        }
        if std::ptr::eq(key, sheet) {
            return Holder::Sheet;
        }
        let mut up = key.sheetParent();
        for _ in 0..SHEET_DEPTH {
            let Some(parent) = up else {
                break;
            };
            let above: &NSWindow = &parent;
            if std::ptr::eq(above, window) || std::ptr::eq(above, sheet) {
                return Holder::Sheet;
            }
            up = parent.sheetParent();
        }
        Holder::Other
    }

    /// Whether key focus is away from a sheet's window and its sheets, from
    /// whether the app is `active` and which window holds key (`None`: no
    /// key window). The window itself never is: it hears its own loss. Its
    /// sheets are while the app is not active; any other window always is.
    /// No key window is away only while the app is not active: in an
    /// active app it is a moment between two windows, key coming back, so
    /// a panel that takes key without activating the app (Spotlight's)
    /// counts as not away: by policy, the window's popover then stays, as
    /// it would after the user finished the sheet.
    pub(super) const fn key_away(active: bool, holder: Option<Holder>) -> bool {
        match holder {
            Some(Holder::Window) => false,
            Some(Holder::Sheet) | None => !active,
            Some(Holder::Other) => true,
        }
    }

    /// Whether a window takes a new sheet. Never once its close has begun
    /// (`closing`: the runner hides it then, its UI thread still running,
    /// and the sheet would show on no window), even while the app is
    /// hidden. Otherwise while it is `visible`, or out of sight only for a
    /// while: `miniaturized`, or ordered out by the app's hiding (⌘H,
    /// `app_hidden`); the sheet shows when the window comes back. A window
    /// out of sight for any other reason takes none.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "pure rule-table inputs: the window's and the app's flags"
    )]
    pub(super) const fn takes_sheet(
        visible: bool,
        miniaturized: bool,
        app_hidden: bool,
        closing: bool,
    ) -> bool {
        !closing && (visible || miniaturized || app_hidden)
    }

    /// The panel, of its kind (an open panel's picks are its `URLs`).
    #[derive(Clone)]
    enum Kind {
        Open(Retained<NSOpenPanel>),
        Save(Retained<NSSavePanel>),
    }

    impl Kind {
        fn panel(&self) -> &NSSavePanel {
            match self {
                Self::Open(open) => open,
                Self::Save(save) => save,
            }
        }
    }

    struct AppKitPanel {
        kind: Kind,
        /// The window it shows on as a sheet; free-standing when `None`.
        sheet_on: Option<Retained<NSWindow>>,
    }

    impl Panel for AppKitPanel {
        fn begin(&self, done: Done) {
            // The block holds the panel until AppKit, having called it once,
            // releases it.
            let kind = self.kind.clone();
            let done = Cell::new(Some(done));
            let completion = block2_06::RcBlock::new(move |response: NSModalResponse| {
                // Inside AppKit's call: nothing may unwind out of it.
                let ran = catch_unwind(AssertUnwindSafe(|| {
                    if let Some(done) = done.take() {
                        done(outcome(&kind, response));
                    }
                }));
                if let Err(payload) = ran {
                    drop_payload(payload);
                    tracing::error!("a panel's completion panicked");
                }
            });
            let panel = self.kind.panel();
            let trace = super::sheet_key_trace_on();
            if trace {
                key_trace("begin", self.sheet_on.as_deref(), panel);
            }
            match &self.sheet_on {
                Some(window) => {
                    panel.beginSheetModalForWindow_completionHandler(window, &completion)
                }
                None => panel.beginWithCompletionHandler(&completion),
            }
            if trace {
                key_trace("began", self.sheet_on.as_deref(), panel);
            }
        }

        /// `cancel:`, as the user's Cancel. A sheet still queued behind
        /// another (begun while one was attached: a replaced sheet's, as
        /// it animates out) is in its window's `sheets` but not yet shown.
        /// AppKit's headers describe the queue on the window, and say
        /// nothing of `cancel:` ending a queued sheet. So when `cancel:`
        /// leaves it queued, the end asks the window
        /// (`endSheet:returnCode:`), then orders the panel out: otherwise
        /// it could show later with no entry, a sheet nobody waits for. A
        /// sheet shown is ended by `cancel:` alone.
        fn end(&self) {
            let panel = self.kind.panel();
            let queued = self
                .sheet_on
                .as_deref()
                .filter(|window| queued_on(window, panel));
            // SAFETY: `cancel:` takes any sender; nil is the usual one.
            unsafe { panel.cancel(None) };
            let Some(window) = queued else {
                return;
            };
            super::add(&super::QUEUED, 1);
            if queued_on(window, panel) {
                super::add(&super::QUEUED_LEFT, 1);
                tracing::debug!("cancel: left a queued sheet queued; its window ends it");
                window.endSheet_returnCode(panel, NSModalResponseCancel);
                panel.orderOut(None);
            }
        }

        /// AppKit's key window and the app's activity ([`key_away`]), read
        /// once as the sheet leaves. The window is asked itself first: it
        /// must never be sent a loss while it is key, also while the app's
        /// key window does not name it yet. A sheet-key trace line has what
        /// was read, the key window by class.
        fn key_elsewhere(&self) -> bool {
            let Some(window) = self.sheet_on.as_deref() else {
                return false;
            };
            let Some(mtm) = MainThreadMarker::new() else {
                return false;
            };
            let app = NSApplication::sharedApplication(mtm);
            let active = app.isActive();
            let key = app.keyWindow();
            let window_key = window.isKeyWindow();
            let holder = if window_key {
                Some(Holder::Window)
            } else {
                key.as_deref()
                    .map(|key| holder(key, window, self.kind.panel()))
            };
            let away = key_away(active, holder);
            if super::sheet_key_trace_on() {
                super::sheet_key_trace(format_args!(
                    "left app_active={active} window_key={window_key} holder={holder:?} \
                     key={:?} away={away}",
                    key.as_deref().map(|key| key.class().name()),
                ));
            }
            away
        }
    }

    /// A sheet-key trace line at `step`: whether the app is active, whether
    /// `window` (the sheet's parent) and `panel` are key, and the key
    /// window's class.
    #[cold]
    #[inline(never)]
    fn key_trace(step: &str, window: Option<&NSWindow>, panel: &NSWindow) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let key = app.keyWindow();
        super::sheet_key_trace(format_args!(
            "{step} app_active={} window_key={:?} panel_key={} key={:?}",
            app.isActive(),
            window.map(NSWindow::isKeyWindow),
            panel.isKeyWindow(),
            key.as_deref().map(|key| key.class().name()),
        ));
    }

    /// Whether `sheet` waits in `window`'s sheet queue: among its sheets
    /// (shown ones first, then queued ones), and not on screen while its
    /// window is. (A sheet shown on a window out of sight, minimized or
    /// hidden with the app, is not on screen either: it is not queued.)
    fn queued_on(window: &NSWindow, sheet: &NSWindow) -> bool {
        window.isVisible()
            && !sheet.isVisible()
            && window
                .sheets()
                .iter()
                .any(|queued| std::ptr::eq(Retained::as_ptr(&queued), sheet))
    }

    /// How the panel ended, from its response: the picks for OK.
    fn outcome(kind: &Kind, response: NSModalResponse) -> Outcome {
        if response == NSModalResponseOK {
            let paths = match kind {
                Kind::Open(open) => open.URLs().iter().filter_map(|url| path(&url)).collect(),
                Kind::Save(save) => save.URL().and_then(|url| path(&url)).into_iter().collect(),
            };
            Outcome::Picked(paths)
        } else if response == NSModalResponseCancel {
            Outcome::Cancelled
        } else {
            Outcome::Failed(i64::try_from(response).unwrap_or(i64::MIN))
        }
    }

    /// An open panel set up as `spec` asks.
    fn open_panel(
        spec: &OpenPanel,
        mtm: MainThreadMarker,
    ) -> Result<Retained<NSOpenPanel>, HostError> {
        let types = content_types(&spec.types)?;
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(spec.files);
        panel.setCanChooseDirectories(spec.folders);
        panel.setAllowsMultipleSelection(spec.multiple);
        if let Some(title) = &spec.title {
            let title = NSString::from_str(title);
            panel.setTitle(Some(&title));
            // A sheet has no title bar: the message is what shows.
            panel.setMessage(Some(&title));
        }
        if let Some(prompt) = &spec.prompt {
            panel.setPrompt(Some(&NSString::from_str(prompt)));
        }
        set_common(&panel, spec.directory.as_deref(), types.as_deref());
        Ok(panel)
    }

    /// A save panel set up as `spec` asks.
    fn save_panel(
        spec: &SavePanel,
        mtm: MainThreadMarker,
    ) -> Result<Retained<NSSavePanel>, HostError> {
        let types = content_types(&spec.types)?;
        let panel = NSSavePanel::savePanel(mtm);
        if let Some(name) = &spec.name {
            panel.setNameFieldStringValue(&NSString::from_str(name));
        }
        panel.setCanCreateDirectories(spec.create_folders);
        set_common(&panel, spec.directory.as_deref(), types.as_deref());
        Ok(panel)
    }

    /// The directory shown first and the types allowed.
    fn set_common(
        panel: &NSSavePanel,
        directory: Option<&std::path::Path>,
        types: Option<&NSArray<AnyObject>>,
    ) {
        if let Some(directory) = directory.and_then(std::path::Path::to_str) {
            let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(directory), true);
            panel.setDirectoryURL(Some(&url));
        }
        if let Some(types) = types {
            // SAFETY: `allowedContentTypes` (macOS 11) takes an array of
            // `UTType`, which `content_types` made; it is copied.
            let () = unsafe { msg_send![panel, setAllowedContentTypes: types] };
        }
    }

    /// `types` as `UTType`s, in order; `None` when there are none (every
    /// file). An identifier (`public.png`) is looked up as one, and a
    /// string that is not one as a filename extension (`csv`, `.csv`): one
    /// part gives a type, a dynamic one for an extension the system does
    /// not know; a compound one (`tar.gz`) gives none.
    ///
    /// # Errors
    ///
    /// `Unsupported` without the `UTType` class; `Invalid` for a type that
    /// names no file type.
    pub(super) fn content_types(
        types: &[String],
    ) -> Result<Option<Retained<NSArray<AnyObject>>>, HostError> {
        if types.is_empty() {
            return Ok(None);
        }
        let class = AnyClass::get(c"UTType").ok_or(HostError::Unsupported)?;
        let mut found = Vec::with_capacity(types.len());
        for kind in types {
            let kind = kind.trim();
            let by_identifier = || {
                let string = NSString::from_str(kind);
                // SAFETY: `+[UTType typeWithIdentifier:]` takes a string
                // and returns a type or nil.
                let found: Option<Retained<AnyObject>> =
                    unsafe { msg_send![class, typeWithIdentifier: &*string] };
                found
            };
            let by_extension = || {
                let string = NSString::from_str(kind.trim_start_matches('.'));
                // SAFETY: `+[UTType typeWithFilenameExtension:]` takes a
                // string and returns a type or nil.
                let found: Option<Retained<AnyObject>> =
                    unsafe { msg_send![class, typeWithFilenameExtension: &*string] };
                found
            };
            let identifier = kind.contains('.') && !kind.starts_with('.');
            let utt = if identifier {
                by_identifier().or_else(by_extension)
            } else {
                by_extension()
            };
            found.push(utt.ok_or(HostError::Invalid("a type names no file type"))?);
        }
        Ok(Some(NSArray::from_retained_slice(&found)))
    }

    /// `url`'s path, byte for byte as the file system calls take it;
    /// `None` when it is not a file URL.
    fn path(url: &NSURL) -> Option<PathBuf> {
        // SAFETY: a file URL's `fileSystemRepresentation`: no argument, a
        // NUL-terminated C string AppKit autoreleases (or NULL when the
        // path cannot be represented); copied at once, before this main
        // thread's pool can drain.
        let path: *const c_char = unsafe { msg_send![url, fileSystemRepresentation] };
        if path.is_null() {
            return None;
        }
        // SAFETY: non-null, NUL-terminated, alive until the pool drains,
        // which cannot happen inside this call.
        let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
        Some(PathBuf::from(OsStr::from_bytes(bytes)))
    }

    /// `window`'s AppKit window, on the main thread (`_mtm`).
    fn ns_window(
        window: &winit::window::Window,
        _mtm: MainThreadMarker,
    ) -> Option<Retained<NSWindow>> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed handle keeps `ns_view` a live NSView for
        // this call, and this runs on the main thread (`_mtm`), where
        // AppKit's views are used.
        let view: &NSView = unsafe { appkit.ns_view.cast().as_ref() };
        view.window()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The identifier of each type made, as `UTType` reports it.
        fn identifiers(types: &[&str]) -> Result<Vec<String>, HostError> {
            let types: Vec<String> = types.iter().map(|&kind| kind.to_owned()).collect();
            let Some(made) = content_types(&types)? else {
                return Ok(Vec::new());
            };
            Ok(made
                .iter()
                .map(|utt| {
                    // SAFETY: `-[UTType identifier]`: no argument, a string.
                    let id: Retained<NSString> = unsafe { msg_send![&*utt, identifier] };
                    id.to_string()
                })
                .collect())
        }

        /// Identifiers and extensions, with or without a dot, become the
        /// system's types, in order; none means every file. No window: a
        /// type is plain data.
        #[test]
        fn types_become_the_systems_types_in_order() {
            assert_eq!(identifiers(&[]), Ok(Vec::new()));
            assert_eq!(
                identifiers(&["public.png", "csv", ".pdf", " public.plain-text "]),
                Ok(vec![
                    "public.png".to_owned(),
                    "public.comma-separated-values-text".to_owned(),
                    "com.adobe.pdf".to_owned(),
                    "public.plain-text".to_owned(),
                ])
            );
            let unknown = identifiers(&["kuiproofx", "gz"]).expect("dynamic types");
            assert_eq!(unknown.len(), 2, "{unknown:?}");
            assert!(unknown[0].starts_with("dyn."), "{unknown:?}");
            assert_eq!(
                identifiers(&["tar.gz"]),
                Err(HostError::Invalid("a type names no file type")),
                "a compound extension names no type"
            );
        }

        /// A window takes a sheet while visible, minimized or hidden with
        /// the app; never once its close has begun, whatever else holds:
        /// a quit from the Dock while the app is hidden answers
        /// `NoWindow`, not a sheet on a window going away.
        #[test]
        fn a_closing_window_takes_no_sheet_even_while_the_app_is_hidden() {
            // (visible, miniaturized, app hidden, closing) -> takes
            let rows = [
                ((true, false, false, false), true, "visible"),
                ((false, true, false, false), true, "minimized"),
                (
                    (false, false, true, false),
                    true,
                    "ordered out by the app's hiding",
                ),
                (
                    (false, true, true, false),
                    true,
                    "minimized, the app hidden",
                ),
                (
                    (false, false, false, false),
                    false,
                    "out of sight for another reason",
                ),
                ((true, false, false, true), false, "closing, still visible"),
                ((false, false, false, true), false, "hidden for its close"),
                (
                    (false, false, true, true),
                    false,
                    "hidden for its close, the app hidden",
                ),
                ((false, true, false, true), false, "closing while minimized"),
                (
                    (false, true, true, true),
                    false,
                    "closing, minimized, the app hidden",
                ),
            ];
            for ((visible, miniaturized, app_hidden, closing), takes, row) in rows {
                assert_eq!(
                    takes_sheet(visible, miniaturized, app_hidden, closing),
                    takes,
                    "{row}"
                );
            }
        }

        /// Key focus is away from a sheet's window when another window
        /// holds it, or when the app is not active and the window itself
        /// does not; never while the window holds it (it hears its own
        /// loss), nor while its sheets or no window hold it in an active
        /// app (key on its way back).
        #[test]
        fn key_is_away_when_the_app_or_another_window_has_it() {
            let rows = [
                ((false, None), true, "the app in the background"),
                ((false, Some(Holder::Window)), false, "the window itself"),
                ((false, Some(Holder::Sheet)), true, "inactive, a sheet"),
                ((false, Some(Holder::Other)), true, "inactive, another"),
                ((true, Some(Holder::Other)), true, "another window key"),
                ((true, Some(Holder::Window)), false, "the window key"),
                ((true, Some(Holder::Sheet)), false, "its sheet key"),
                ((true, None), false, "no key window yet"),
            ];
            for ((active, holder), away, row) in rows {
                assert_eq!(key_away(active, holder), away, "{row}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use kui_types::host::{OpenPanel, ReplySink, SavePanel};

    use std::future::Future as _;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::app::host_calls::{HostCallCell, HostCallSink, JobRoute};
    use crate::app::host_seam::{HostFuture, ProcessExecutor};
    use crate::event::WindowEvent as HostEvent;
    use crate::input::{EventTimestamp, FocusLossCause, InputEvent};
    use crate::window::WindowId;

    struct Quiet;

    impl HostCallSink for Quiet {
        fn queue(&self, _id: WindowId) {}
    }

    type Log = Arc<Mutex<Vec<Result<HostReply, HostError>>>>;

    struct Record(Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.0.lock().unwrap().push(result);
        }
    }

    /// What the stand-in panels saw.
    #[derive(Default)]
    struct Shelf {
        /// Each panel shown: its parent's host id (or none), and its
        /// completion, held for the test.
        shown: Vec<(Option<u64>, Option<Done>)>,
        /// How many panels were ended.
        ended: u32,
        /// What each panel reports for [`Panel::key_elsewhere`].
        elsewhere: bool,
        /// An end moves key (`elsewhere` flips): as AppKit moves it off a
        /// sheet as the sheet ends.
        flips: bool,
    }

    /// Panels that show nothing: each holds its completion for the test
    /// to run ([`Held::complete`]), and counts its ends without running
    /// it, as a completion AppKit runs later.
    #[derive(Clone, Default)]
    struct Held(Rc<RefCell<Shelf>>);

    struct HeldPanel {
        shelf: Rc<RefCell<Shelf>>,
        parent: Option<u64>,
    }

    impl Panel for HeldPanel {
        fn begin(&self, done: Done) {
            self.shelf
                .borrow_mut()
                .shown
                .push((self.parent, Some(done)));
        }

        fn end(&self) {
            let mut seen = self.shelf.borrow_mut();
            seen.ended += 1;
            if seen.flips {
                seen.elsewhere = !seen.elsewhere;
            }
        }

        fn key_elsewhere(&self) -> bool {
            self.shelf.borrow().elsewhere
        }
    }

    impl Panels for Held {
        fn make(
            &self,
            _: &HostRequest,
            parent: Option<&dyn MainWindow>,
        ) -> Result<Rc<dyn Panel>, HostError> {
            Ok(Rc::new(HeldPanel {
                shelf: Rc::clone(&self.0),
                parent: parent.map(|window| window.cell().host_id()),
            }))
        }
    }

    impl Held {
        /// Run panel `at`'s completion with `outcome`, as AppKit would.
        fn complete(&self, at: usize, outcome: Outcome) {
            let done = self.0.borrow_mut().shown[at].1.take().expect("runs once");
            done(outcome);
        }

        fn ended(&self) -> u32 {
            self.0.borrow().ended
        }

        /// Where the panels report key focus to be from now on.
        fn key_elsewhere(&self, elsewhere: bool) {
            self.0.borrow_mut().elsewhere = elsewhere;
        }

        /// Whether an end moves key from now on.
        fn flip_key_on_end(&self, flips: bool) {
            self.0.borrow_mut().flips = flips;
        }
    }

    /// Panels whose completion runs at once, as AppKit may run it: inside
    /// `end` (a `cancel:` that ends the panel as it returns), or inside
    /// `begin` when `fails` holds a status (a panel that cannot show).
    #[derive(Clone, Default)]
    struct AtOnce {
        fails: Option<i64>,
        ended: Rc<Cell<u32>>,
        /// What each panel reports for [`Panel::key_elsewhere`].
        elsewhere: bool,
    }

    struct AtOncePanel {
        fails: Option<i64>,
        done: Cell<Option<Done>>,
        ended: Rc<Cell<u32>>,
        elsewhere: bool,
    }

    impl Panel for AtOncePanel {
        fn begin(&self, done: Done) {
            match self.fails {
                Some(status) => done(Outcome::Failed(status)),
                None => self.done.set(Some(done)),
            }
        }

        fn end(&self) {
            self.ended.set(self.ended.get() + 1);
            if let Some(done) = self.done.take() {
                done(Outcome::Cancelled);
            }
        }

        fn key_elsewhere(&self) -> bool {
            self.elsewhere
        }
    }

    impl Panels for AtOnce {
        fn make(
            &self,
            _: &HostRequest,
            _: Option<&dyn MainWindow>,
        ) -> Result<Rc<dyn Panel>, HostError> {
            Ok(Rc::new(AtOncePanel {
                fails: self.fails,
                done: Cell::new(None),
                ended: Rc::clone(&self.ended),
                elsewhere: self.elsewhere,
            }))
        }
    }

    /// The losses of key sent to a [`Parent`], and how many answers and
    /// ended panels `watch` held at each.
    #[derive(Default)]
    struct Key {
        sent: Cell<u32>,
        watch: RefCell<Option<(Log, Held)>>,
        seen: RefCell<Vec<(usize, u32)>>,
    }

    struct Parent(HostCallCell, Rc<Key>);

    impl MainWindow for Parent {
        fn cell(&self) -> &HostCallCell {
            &self.0
        }

        fn make_calls(&self) {}

        fn send_focus_lost(&self) {
            let key = &self.1;
            key.sent.set(key.sent.get() + 1);
            if let Some((log, held)) = key.watch.borrow().as_ref() {
                let answers = log.lock().unwrap().len();
                key.seen.borrow_mut().push((answers, held.ended()));
            }
        }
    }

    fn parent() -> Rc<dyn MainWindow> {
        keyed().0
    }

    /// A parent, and the losses of key sent to it.
    fn keyed() -> (Rc<dyn MainWindow>, Rc<Key>) {
        let key = Rc::new(Key::default());
        let cell = HostCallCell::new(WindowId::next(), Arc::new(Quiet));
        (Rc::new(Parent(cell, Rc::clone(&key))), key)
    }

    fn job(log: &Log, request: impl Into<HostRequest>, window: Option<u64>) -> HostJob {
        let mut job = HostJob::new(request.into(), Some(Box::new(Record(Arc::clone(log)))));
        job.window = window;
        job
    }

    fn rig() -> (Rc<Sheets>, Held, Log) {
        let held = Held::default();
        (Sheets::new(Box::new(held.clone())), held, Log::default())
    }

    /// The answers so far (a panel's: a reply holds no secret here).
    fn log_of(log: &Log) -> Vec<Result<HostReply, HostError>> {
        let copy = |reply: &HostReply| match reply {
            HostReply::Paths(paths) => HostReply::Paths(paths.clone()),
            HostReply::Path(path) => HostReply::Path(path.clone()),
            other => panic!("not a panel's answer: {other:?}"),
        };
        log.lock()
            .unwrap()
            .iter()
            .map(|result| result.as_ref().map(copy).map_err(|error| *error))
            .collect()
    }

    /// The round trip: the sheet shows on its window, the user picks, the
    /// picks answer and the entry leaves the table.
    #[test]
    fn a_pick_answers_the_paths() {
        let (sheets, held, log) = rig();
        let window = parent();
        let host_id = window.cell().host_id();
        sheets.show(
            job(&log, OpenPanel::files().multiple(), Some(host_id)),
            Some(&window),
        );
        sheets.show(job(&log, SavePanel::new(), None), None);
        assert_eq!(sheets.len(), 2);
        assert!(log_of(&log).is_empty(), "nothing answers before a pick");
        let picked = vec![PathBuf::from("/tmp/a.csv"), PathBuf::from("/tmp/b.csv")];
        held.complete(0, Outcome::Picked(picked.clone()));
        held.complete(1, Outcome::Picked(vec![PathBuf::from("/tmp/c.csv")]));
        assert_eq!(
            log_of(&log),
            [
                Ok(HostReply::Paths(picked)),
                Ok(HostReply::Path(Some(PathBuf::from("/tmp/c.csv")))),
            ]
        );
        assert_eq!(sheets.len(), 0);
        assert_eq!(held.0.borrow().shown[0].0, Some(host_id), "a sheet on it");
        assert_eq!(held.0.borrow().shown[1].0, None, "free-standing");
    }

    /// The user's Cancel is an answer, an empty one; a panel that could not
    /// show answers the OS's status.
    #[test]
    fn a_cancel_answers_empty_and_a_failure_its_status() {
        let (sheets, held, log) = rig();
        sheets.show(job(&log, OpenPanel::files(), None), None);
        sheets.show(job(&log, SavePanel::new(), None), None);
        sheets.show(job(&log, OpenPanel::folders(), None), None);
        held.complete(0, Outcome::Cancelled);
        held.complete(1, Outcome::Cancelled);
        held.complete(2, Outcome::Failed(-1001));
        assert_eq!(
            log_of(&log),
            [
                Ok(HostReply::Paths(Vec::new())),
                Ok(HostReply::Path(None)),
                Err(HostError::Os(-1001)),
            ]
        );
    }

    /// One sheet per window: a second request answers `Busy` and shows
    /// nothing; another window, and a free-standing panel, still show.
    #[test]
    fn a_second_sheet_on_a_window_answers_busy() {
        let (sheets, held, log) = rig();
        let (one, two) = (parent(), parent());
        let (id1, id2) = (one.cell().host_id(), two.cell().host_id());
        sheets.show(job(&log, OpenPanel::files(), Some(id1)), Some(&one));
        sheets.show(job(&log, SavePanel::new(), Some(id1)), Some(&one));
        sheets.show(job(&log, SavePanel::new(), Some(id2)), Some(&two));
        sheets.show(job(&log, OpenPanel::files(), None), None);
        sheets.show(job(&log, OpenPanel::files(), None), None);
        assert_eq!(log_of(&log), [Err(HostError::Busy)]);
        assert_eq!(held.0.borrow().shown.len(), 4);
        held.complete(0, Outcome::Cancelled);
        sheets.show(job(&log, SavePanel::new(), Some(id1)), Some(&one));
        assert_eq!(held.0.borrow().shown.len(), 5, "free again once answered");
    }

    /// AppKit may run a completion inside the call that ends its panel, or
    /// inside the show. The table holds no borrow across either and takes
    /// an entry out before it ends it, so a close answers exactly one
    /// `Lost` (not the end's empty pick), a cancel answers nothing, and a
    /// show that fails at once answers its status and leaves no entry.
    #[test]
    fn a_completion_run_inside_the_end_or_the_show_answers_once() {
        let window = parent();
        let id = window.cell().host_id();
        let at_once = AtOnce::default();
        let ended = Rc::clone(&at_once.ended);
        let sheets = Sheets::new(Box::new(at_once));
        let log = Log::default();
        sheets.show(job(&log, OpenPanel::files(), Some(id)), Some(&window));
        assert_eq!(sheets.end_window(id), 1);
        assert_eq!(
            log_of(&log),
            [Err(HostError::Lost)],
            "one Lost, no empty pick"
        );
        let cancelled = job(&log, SavePanel::new(), Some(id));
        let ticket = cancelled.ticket;
        sheets.show(cancelled, Some(&window));
        assert!(sheets.cancel(ticket));
        sheets.show(job(&log, SavePanel::new(), None), None);
        assert_eq!(sheets.end_all(), 1);
        assert_eq!(
            log_of(&log),
            [Err(HostError::Lost), Err(HostError::Lost)],
            "the cancel answered nothing; the stop one Lost"
        );
        assert_eq!(ended.get(), 3);
        assert_eq!(sheets.len(), 0);

        let failing = Sheets::new(Box::new(AtOnce {
            fails: Some(-2),
            ..AtOnce::default()
        }));
        let log = Log::default();
        failing.show(job(&log, OpenPanel::files(), Some(id)), Some(&window));
        assert_eq!(log_of(&log), [Err(HostError::Os(-2))]);
        assert_eq!(failing.len(), 0, "its entry left with its answer");
        failing.show(job(&log, OpenPanel::files(), Some(id)), Some(&window));
        assert_eq!(
            log_of(&log),
            [Err(HostError::Os(-2)), Err(HostError::Os(-2))],
            "the window is free again: no Busy"
        );
    }

    /// A window that closes with a sheet up: the sheet answers `Lost`, not
    /// an empty answer, and ends; its completion, run after the close as
    /// the end's Cancel, answers nothing. The other window's sheet stays.
    #[test]
    fn a_close_answers_lost_even_when_the_completion_runs_after() {
        let (sheets, held, log) = rig();
        let (one, two) = (parent(), parent());
        let (id1, id2) = (one.cell().host_id(), two.cell().host_id());
        sheets.show(job(&log, OpenPanel::files(), Some(id1)), Some(&one));
        sheets.show(job(&log, OpenPanel::files(), Some(id2)), Some(&two));
        assert_eq!(sheets.end_window(id1), 1);
        assert_eq!(log_of(&log), [Err(HostError::Lost)]);
        assert_eq!(held.ended(), 1, "the sheet ended after its answer");
        held.complete(0, Outcome::Cancelled);
        assert_eq!(log_of(&log), [Err(HostError::Lost)], "no second answer");
        assert_eq!(sheets.len(), 1, "the other window's sheet stays");
        assert_eq!(sheets.end_window(id1), 0, "nothing left on it");
        assert_eq!(sheets.end_all(), 1);
        held.complete(1, Outcome::Picked(vec![PathBuf::from("/tmp/a")]));
        assert_eq!(log_of(&log), [Err(HostError::Lost), Err(HostError::Lost)]);
        assert_eq!(held.ended(), 2);
    }

    /// A cancel of a showing panel takes it out unanswered and ends it; a
    /// cancel of a ticket not showing does nothing. The end is counted, and
    /// so is its completion as it runs ([`panel_ends`]; other tests count
    /// too, so only a rise is checked).
    #[test]
    fn a_cancel_ends_its_panel_unanswered() {
        let (sheets, held, log) = rig();
        let first = job(&log, OpenPanel::files(), None);
        let ticket = first.ticket;
        sheets.show(first, None);
        assert!(!sheets.cancel(Ticket::next()), "not showing");
        assert_eq!(held.ended(), 0);
        let before = panel_ends();
        assert!(sheets.cancel(ticket));
        assert_eq!(held.ended(), 1);
        let ended = panel_ends();
        assert!(ended.ended > before.ended, "the end counted");
        held.complete(0, Outcome::Cancelled);
        assert!(
            panel_ends().settled > ended.settled,
            "its completion counted"
        );
        assert!(log_of(&log).is_empty(), "its requester had gone");
        assert!(!sheets.cancel(ticket), "once");
    }

    /// The request's check comes first, and a panel that cannot be made
    /// answers why; neither enters the table.
    #[test]
    fn a_refused_panel_answers_at_once() {
        let (sheets, _held, log) = rig();
        let neither = OpenPanel {
            files: false,
            ..OpenPanel::files()
        };
        sheets.show(job(&log, neither, None), None);
        let none = Sheets::new(Box::new(NoPanels));
        none.show(job(&log, SavePanel::new(), None), None);
        assert_eq!(
            log_of(&log),
            [
                Err(HostError::Invalid(
                    "the panel picks neither files nor folders"
                )),
                Err(HostError::Unsupported),
            ]
        );
        assert_eq!(sheets.len() + none.len(), 0);
    }

    /// A completion whose answer panics (the requester's conversion) does
    /// not unwind into AppKit: the entry leaves the table, and the panic
    /// is caught.
    #[test]
    fn a_panicking_answer_does_not_unwind_out_of_the_completion() {
        struct Panics;
        impl ReplySink for Panics {
            fn reply(self: Box<Self>, _: Result<HostReply, HostError>) {
                panic!("a conversion that panics");
            }
        }
        let (sheets, held, _log) = rig();
        let job = HostJob::new(OpenPanel::files().into(), Some(Box::new(Panics)));
        sheets.show(job, None);
        held.complete(0, Outcome::Picked(Vec::new()));
        assert_eq!(sheets.len(), 0);
    }

    /// A window's sheet that leaves with key focus away from the window
    /// and its sheets (the app in the background, or another window key)
    /// sends the window the loss of key it missed: its last went to the
    /// sheet. A cancel sends one before its end, from where key is then
    /// (AppKit moves key off the sheet as it ends, and a gain the end gives
    /// the window must come after the loss); a completion sends one after
    /// its answer, also when it runs inside the show (a sheet that cannot
    /// show). Nothing is sent while key is on the window or its sheets, for
    /// a free-standing panel, at a close, or once the window has gone, and
    /// only what is sent is counted. Through the executor, the window it
    /// found is the one sent to. (Only this test sends, so the count's
    /// growth is its own.)
    #[test]
    fn a_sheet_that_leaves_with_key_elsewhere_sends_a_loss() {
        let before = focus_losses().sent;
        let (sheets, held, log) = rig();
        let (window, key) = keyed();
        *key.watch.borrow_mut() = Some((Arc::clone(&log), held.clone()));
        let id = window.cell().host_id();
        held.key_elsewhere(true);
        held.flip_key_on_end(true);
        let panel = job(&log, OpenPanel::files(), Some(id));
        let ticket = panel.ticket;
        sheets.show(panel, Some(&window));
        assert_eq!(key.sent.get(), 0, "nothing while it shows");
        assert!(sheets.cancel(ticket));
        assert_eq!(key.sent.get(), 1, "cancelled in the background");
        let panel = job(&log, OpenPanel::files(), Some(id));
        let ticket = panel.ticket;
        sheets.show(panel, Some(&window));
        assert!(sheets.cancel(ticket));
        assert_eq!(
            key.sent.get(),
            1,
            "cancelled in the foreground, key moving as it ends"
        );
        held.flip_key_on_end(false);
        sheets.show(job(&log, SavePanel::new(), Some(id)), Some(&window));
        held.complete(2, Outcome::Cancelled);
        assert_eq!(key.sent.get(), 2, "completed in the background");
        assert_eq!(
            *key.seen.borrow(),
            [(0, 0), (1, 2)],
            "a cancel answers nothing and sends before its end; a \
             completion's answer goes first (two panels ended by then)"
        );
        held.key_elsewhere(false);
        sheets.show(job(&log, OpenPanel::files(), Some(id)), Some(&window));
        held.complete(3, Outcome::Picked(vec![PathBuf::from("/tmp/a.csv")]));
        assert_eq!(key.sent.get(), 2, "key on the window or its sheet");
        held.key_elsewhere(true);
        sheets.show(job(&log, OpenPanel::files(), None), None);
        held.complete(4, Outcome::Cancelled);
        assert_eq!(key.sent.get(), 2, "a free-standing panel");
        sheets.show(job(&log, OpenPanel::files(), Some(id)), Some(&window));
        assert_eq!(sheets.end_window(id), 1);
        held.complete(5, Outcome::Cancelled);
        assert_eq!(key.sent.get(), 2, "a close");
        let panel = job(&log, OpenPanel::files(), Some(id));
        let ticket = panel.ticket;
        sheets.show(panel, Some(&window));
        drop(window);
        assert!(sheets.cancel(ticket));
        assert_eq!(key.sent.get(), 2, "the window gone");
        assert_eq!(sheets.len(), 0);

        let (window, key) = keyed();
        let id = window.cell().host_id();
        for (elsewhere, sent) in [(true, 1), (false, 1)] {
            let failing = Sheets::new(Box::new(AtOnce {
                fails: Some(-2),
                elsewhere,
                ..AtOnce::default()
            }));
            failing.show(job(&log, OpenPanel::files(), Some(id)), Some(&window));
            assert_eq!(key.sent.get(), sent, "it could not show, {elsewhere}");
        }

        let (executor, served, _wakes) = executor();
        let key = Rc::new(Key::default());
        let cell = HostCallCell::new(WindowId::next(), Arc::new(Quiet))
            .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>);
        let window: Rc<dyn MainWindow> = Rc::new(Parent(cell, Rc::clone(&key)));
        executor.add(Rc::clone(&window));
        served.key_elsewhere(true);
        let panel = job(&log, OpenPanel::files(), None);
        let cancel = panel.request.cancel_of(panel.ticket);
        window.cell().hand_off(&mut vec![panel]);
        executor.drain();
        assert_eq!(executor.sheets_showing(), 1);
        window
            .cell()
            .hand_off(&mut vec![HostJob::new(cancel, None)]);
        executor.drain();
        assert_eq!(key.sent.get(), 1, "through the executor");
        assert_eq!(focus_losses().sent - before, 4, "only what is sent");
    }

    /// A show that panics never leaves an entry behind: it answers `Lost`.
    #[test]
    fn a_panicking_show_answers_lost() {
        struct Bad;
        impl Panel for Bad {
            fn begin(&self, _: Done) {
                panic!("a show that panics");
            }
            fn end(&self) {}
        }
        struct Makes;
        impl Panels for Makes {
            fn make(
                &self,
                _: &HostRequest,
                _: Option<&dyn MainWindow>,
            ) -> Result<Rc<dyn Panel>, HostError> {
                Ok(Rc::new(Bad))
            }
        }
        let sheets = Sheets::new(Box::new(Makes));
        let log = Log::default();
        sheets.show(job(&log, OpenPanel::files(), None), None);
        assert_eq!(log_of(&log), [Err(HostError::Lost)]);
        assert_eq!(sheets.len(), 0);
    }

    /// The executor's wake, counted.
    #[derive(Default)]
    struct Wakes(std::sync::atomic::AtomicU32);

    impl crate::app::ime_slot::ImeWake for Wakes {
        fn wake(&self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl Wakes {
        fn count(&self) -> u32 {
            self.0.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    /// A window the executor serves, its cell routed through the seam, and
    /// whether its close has begun.
    struct Served(Arc<HostCallCell>, bool);

    impl MainWindow for Served {
        fn cell(&self) -> &HostCallCell {
            &self.0
        }

        fn make_calls(&self) {}

        fn closing(&self) -> bool {
            self.1
        }
    }

    /// An executor whose panels are held stand-ins; any other main job
    /// answers `Done`.
    fn executor() -> (Rc<ProcessExecutor>, Held, Arc<Wakes>) {
        let held = Held::default();
        let wakes = Arc::new(Wakes::default());
        let executor = ProcessExecutor::with_panels(
            Arc::clone(&wakes) as Arc<dyn crate::app::ime_slot::ImeWake>,
            Box::new(|job: HostJob| {
                job.answer(Ok(HostReply::Done));
            }),
            Box::new(drop),
            Box::new(held.clone()),
        );
        (executor, held, wakes)
    }

    fn served(executor: &ProcessExecutor) -> Arc<HostCallCell> {
        served_as(executor, false)
    }

    fn served_as(executor: &ProcessExecutor, closing: bool) -> Arc<HostCallCell> {
        let cell = Arc::new(
            HostCallCell::new(WindowId::next(), Arc::new(Quiet))
                .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>),
        );
        executor.add(Rc::new(Served(Arc::clone(&cell), closing)));
        cell
    }

    fn poll<T>(future: &mut HostFuture<T>) -> Poll<Result<T, HostError>> {
        Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    /// A window's panel shows as a sheet on that window, found by the
    /// host id its hand-off stamped; its cancel wakes the executor, which
    /// takes it out unanswered and ends it. A second panel on that window
    /// while one shows answers `Busy`.
    #[test]
    fn a_windows_panel_is_a_sheet_its_cancel_closes() {
        let (executor, held, wakes) = executor();
        let cell = served(&executor);
        let log = Log::default();
        let panel = job(&log, OpenPanel::files(), None);
        let cancel = panel.request.cancel_of(panel.ticket);
        cell.hand_off(&mut vec![panel]);
        assert_eq!(wakes.count(), 1);
        executor.drain();
        assert_eq!(executor.sheets_showing(), 1);
        assert_eq!(held.0.borrow().shown[0].0, Some(cell.host_id()), "a sheet");
        cell.hand_off(&mut vec![job(&log, SavePanel::new(), None)]);
        executor.drain();
        assert_eq!(log_of(&log), [Err(HostError::Busy)]);
        cell.hand_off(&mut vec![HostJob::new(cancel, None)]);
        assert_eq!(wakes.count(), 3, "the panel's cancel woke the executor");
        executor.drain();
        assert_eq!(held.ended(), 1, "the cancel ended the sheet");
        assert_eq!(executor.sheets_showing(), 0);
        held.complete(0, Outcome::Cancelled);
        assert_eq!(log_of(&log), [Err(HostError::Busy)], "nothing more");
    }

    /// The cause the executor tags a focus loss of `window` with, from the
    /// translator's `Elsewhere`.
    fn lost(executor: &ProcessExecutor, window: &HostCallCell) -> FocusLossCause {
        let mut event = HostEvent::Input(InputEvent::WindowFocusLost {
            cause: FocusLossCause::Elsewhere,
            timestamp: EventTimestamp::now(),
        });
        executor.tag_focus_loss(window.host_id(), &mut event);
        match event {
            HostEvent::Input(InputEvent::WindowFocusLost { cause, .. }) => cause,
            other => panic!("a focus loss, not {other:?}"),
        }
    }

    /// A window's loss of key focus while its sheet shows went to that
    /// sheet: tagged `OwnSheet` from the show until its completion or its
    /// cancel takes it out. Another window's loss, a loss while only a
    /// free-standing panel shows, and any other event keep what the
    /// translator wrote. Each loss is counted by its cause, nothing else.
    /// (Only this test tags, so the counts' growth is its own.)
    #[test]
    fn a_loss_of_key_to_the_windows_own_sheet_is_tagged() {
        let before = focus_losses();
        let (executor, held, _wakes) = executor();
        let cell = served(&executor);
        let other = served(&executor);
        assert_eq!(
            lost(&executor, &cell),
            FocusLossCause::Elsewhere,
            "no panel"
        );
        let free = executor.handle().request(OpenPanel::files());
        executor.drain();
        assert_eq!(held.0.borrow().shown[0].0, None, "free-standing");
        assert_eq!(
            lost(&executor, &cell),
            FocusLossCause::Elsewhere,
            "a free-standing panel is not the window's"
        );
        let log = Log::default();
        cell.hand_off(&mut vec![job(&log, OpenPanel::files(), None)]);
        executor.drain();
        assert_eq!(held.0.borrow().shown[1].0, Some(cell.host_id()), "a sheet");
        assert_eq!(lost(&executor, &cell), FocusLossCause::OwnSheet);
        assert_eq!(
            lost(&executor, &other),
            FocusLossCause::Elsewhere,
            "another window's loss"
        );
        let mut gained = HostEvent::Input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        });
        executor.tag_focus_loss(cell.host_id(), &mut gained);
        assert!(
            matches!(
                gained,
                HostEvent::Input(InputEvent::WindowFocusGained { .. })
            ),
            "{gained:?}"
        );
        held.complete(1, Outcome::Cancelled);
        assert_eq!(
            lost(&executor, &cell),
            FocusLossCause::Elsewhere,
            "its completion ran"
        );
        let panel = job(&log, SavePanel::new(), None);
        let cancel = panel.request.cancel_of(panel.ticket);
        cell.hand_off(&mut vec![panel]);
        executor.drain();
        assert_eq!(lost(&executor, &cell), FocusLossCause::OwnSheet);
        cell.hand_off(&mut vec![HostJob::new(cancel, None)]);
        executor.drain();
        assert_eq!(
            lost(&executor, &cell),
            FocusLossCause::Elsewhere,
            "its cancel took it out"
        );
        drop(free);
        let after = focus_losses();
        assert_eq!(
            (
                after.own_sheet - before.own_sheet,
                after.other - before.other,
                after.gained - before.gained
            ),
            (2, 5, 1),
            "seven losses, two to the sheet; the gain is counted apart"
        );
    }

    /// A handle's panel shows free-standing and answers its future; a
    /// future dropped while its panel shows wakes the executor, which ends
    /// the panel.
    #[test]
    fn a_handles_panel_is_free_standing() {
        let (executor, held, wakes) = executor();
        let handle = executor.handle();
        let mut future = handle.request(SavePanel::new());
        executor.drain();
        assert_eq!(held.0.borrow().shown[0].0, None, "free-standing");
        assert!(poll(&mut future).is_pending());
        held.complete(0, Outcome::Picked(vec![PathBuf::from("/tmp/a.csv")]));
        assert_eq!(
            poll(&mut future),
            Poll::Ready(Ok(Some(PathBuf::from("/tmp/a.csv"))))
        );
        let dropped = handle.request(OpenPanel::folders());
        executor.drain();
        let before = wakes.count();
        drop(dropped);
        assert_eq!(wakes.count(), before + 1, "its cancel woke the executor");
        executor.drain();
        assert_eq!(held.ended(), 1);
        assert_eq!(executor.sheets_showing(), 0);
    }

    /// A window that closes answers its sheet `Lost` and ends it, and the
    /// stop does the same for a free-standing panel; their completions,
    /// run after, answer nothing more. A panel for a window that has left
    /// the executor answers `NoWindow`; a window removed with its sheet
    /// still up (no close ended it) answers it `Lost` too. Each end is
    /// counted by when it came ([`panel_ends`]): a close's before the
    /// window hid, a close's after it, a removal's. (Only this test ends
    /// sheets through the executor, so its counts are its own.)
    #[test]
    fn a_close_and_the_stop_answer_lost() {
        let before = panel_ends();
        let (executor, held, _wakes) = executor();
        let cell = served(&executor);
        let log = Log::default();
        cell.hand_off(&mut vec![job(&log, OpenPanel::files(), None)]);
        executor.drain();
        let mut future = executor.handle().request(OpenPanel::files());
        executor.drain();
        assert_eq!(executor.sheets_showing(), 2);
        assert_eq!(executor.end_sheets(cell.host_id()), 1);
        assert_eq!(log_of(&log), [Err(HostError::Lost)]);
        held.complete(0, Outcome::Cancelled);
        assert_eq!(log_of(&log), [Err(HostError::Lost)], "not an empty answer");
        let gone = served(&executor);
        gone.hand_off(&mut vec![job(&log, SavePanel::new(), None)]);
        executor.remove(gone.id());
        executor.drain();
        assert_eq!(
            log_of(&log),
            [Err(HostError::Lost), Err(HostError::NoWindow)],
            "its window had left the executor"
        );
        let left = served(&executor);
        left.hand_off(&mut vec![job(&log, SavePanel::new(), None)]);
        executor.drain();
        assert_eq!(executor.sheets_showing(), 2);
        executor.remove(left.id());
        assert_eq!(
            log_of(&log),
            [
                Err(HostError::Lost),
                Err(HostError::NoWindow),
                Err(HostError::Lost)
            ],
            "a window removed with its sheet up ends it too"
        );
        executor.stop_main();
        assert_eq!(poll(&mut future), Poll::Ready(Err(HostError::Lost)));
        held.complete(1, Outcome::Picked(vec![PathBuf::from("/tmp/a")]));
        held.complete(2, Outcome::Cancelled);
        assert_eq!(held.ended(), 3);
        assert_eq!(executor.sheets_showing(), 0);
        // A close that ends its sheets only once its window has hidden
        // counts apart (the stand-in makes a sheet on any window; refusing
        // a closing one is `takes_sheet`'s).
        let hidden = served_as(&executor, true);
        hidden.hand_off(&mut vec![job(&log, OpenPanel::files(), None)]);
        executor.drain();
        assert_eq!(executor.end_sheets(hidden.host_id()), 1);
        let after = panel_ends();
        assert_eq!(
            (
                after.at_close - before.at_close,
                after.after_hide - before.after_hide,
                after.at_removal - before.at_removal,
            ),
            (1, 1, 1),
            "one close before its hide, one after, one removal"
        );
    }

    /// The table dropped with panels showing (the executor gone): each
    /// answers `Lost` and ends.
    #[test]
    fn a_dropped_table_answers_lost_and_ends() {
        let (sheets, held, log) = rig();
        sheets.show(job(&log, OpenPanel::files(), None), None);
        drop(sheets);
        assert_eq!(log_of(&log), [Err(HostError::Lost)]);
        assert_eq!(held.ended(), 1);
        held.complete(0, Outcome::Cancelled);
        assert_eq!(log_of(&log), [Err(HostError::Lost)]);
    }
}
