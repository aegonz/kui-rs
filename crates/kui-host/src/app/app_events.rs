//! The app event route (host-seam note §3.4): links with one of the app's
//! URL schemes, and files opened from the Finder or dropped on its Dock
//! icon, sent to the app's owner window.
//!
//! macOS sends both as Apple Events: the GetURL event (`'GURL'`/`'GURL'`)
//! for a link, the open-documents event (`'aevt'`/`'odoc'`) for files. A
//! never-released target, `KuiAppEventTarget` ([`AppEvents::install`]),
//! turns each into an [`AppEvent`] and appends it to the route
//! (`AppEventRoute`, its thread-safe side) under its lock, then signals the
//! process executor's wake. The executor's pass
//! ([`super::host_seam::ProcessExecutor`]) moves the events, in arrival
//! order, into the owner window's sink: the runner sends each down the
//! window's channel as `WindowEvent::App`, and the UI thread runs the app's
//! handlers there, in order with its input.
//!
//! **The launch buffer.** A link that launches the app arrives while it is
//! still launching, before any window exists (about 1 ms before
//! `applicationDidFinishLaunching:`). Until the owner's setup has run
//! ([`AppEvents::ready`]) the route holds what arrives, in order, up to
//! [`EVENT_BOUND`] events: the next is dropped and counted
//! ([`AppEvents::dropped`]), with one warning. The runner calls `ready`
//! before the window's UI thread starts, so the window handles them before
//! its first frame. No handler by then: the held events are dropped with
//! one warning, and so is every later one. After the exit has begun
//! ([`AppEvents::close`]) an event is dropped, with a warning for the
//! first.
//!
//! **Limits**, at launch and after: a URL over [`MAX_URL_BYTES`] is
//! dropped (room for a sign-in callback's tokens), and an open-documents
//! list keeps its first [`MAX_FILES`] files and counts the rest as refused;
//! each with a warning. An item of that list is refused when it is over its
//! own limit ([`MAX_FILE_URL_BYTES`]) or its path is over the system's. The same bound of [`EVENT_BOUND`] events waiting for the
//! executor's pass holds after `ready`.
//!
//! **Security.** Any app or web page can open a custom-scheme URL. The
//! route passes the string as data and never parses it: an app checks an
//! OAuth `state` value and accepts only the paths it expects.
//!
//! **When the target is installed** ([`AppEvents::install`], directly
//! before the event loop runs). AppKit leaves the GetURL handler alone, so
//! the direct install catches a launch link. AppKit sets its own
//! open-documents handler as it finishes launching, over any set before
//! (after `finishLaunching` an open-documents event no longer reaches a
//! handler installed before it); an
//! observer of `NSApplicationWillFinishLaunchingNotification`, which AppKit
//! posts after that install and before it handles the launch's events,
//! sets the open-documents handler again (the real launch is a window
//! check: kui-proofs' `url_echo`). winit's application delegate is not
//! touched.
//!
//! **Cost.** No allocation, lock or atomic on the frame path. Idle, as
//! measured on the host's headless timing rows against the loop before
//! the route: while the window loop's event drain was inlined into its
//! iteration, this variant's code there (`WindowEvent::App`'s arms and its
//! string's and file list's drop) cost an idle refresh 7 instructions it
//! never runs (661 to 668 per paced idle refresh, +1.06 %); with the drain
//! out of line, an idle refresh reads 616 (-6.8 %), and the frame rows
//! 0.1 % to 0.5 % less. Per event: one lock, one string or file list (each
//! event owns them: one allocation for a URL, three for a file; events are
//! rare), one wake;
//! on the executor's pass one atomic load while none waits, and per event
//! a send down the window's channel.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kui_types::files::Files;
use parking_lot::Mutex;

use crate::app::host_seam::drop_payload;
use crate::app::ime_slot::ImeWake;

/// What the OS asks of the app as a whole, sent to its owner window
/// ([`AppEvents`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    /// A link with one of the app's URL schemes (the GetURL Apple Event),
    /// as the OS gave it. **Untrusted input:** any app or web page can open
    /// it; check what it carries (an OAuth `state`) before acting on it.
    /// **It may carry a sign-in code or token: do not log it** (nor the
    /// event's `Debug` form, which prints it whole).
    OpenUrl(String),
    /// Files opened from the Finder or dropped on the app's Dock icon (the
    /// open-documents Apple Event), at most [`MAX_FILES`]: the same value
    /// as the open panel gives. What was sent with them and is no file on
    /// this machine, is a folder (also a document that is one on disk, such
    /// as `.rtfd`), or is past the limit, counts as refused.
    OpenFiles(Files),
}

/// The most events the route holds for the owner window: before its setup
/// has run (the launch buffer), and after, until the process executor's
/// pass. A launch brings one or two.
pub const EVENT_BOUND: usize = 32;

/// The longest URL an [`AppEvent::OpenUrl`] carries, in UTF-8 bytes
/// (64 KiB); a longer one is dropped.
pub const MAX_URL_BYTES: usize = 64 * 1024;

/// The most files an [`AppEvent::OpenFiles`] carries; the rest of a longer
/// list count as refused.
pub const MAX_FILES: usize = 4096;

/// The longest file URL an open event's item may hold, in bytes.
///
/// It has room for the longest path macOS takes (`PATH_MAX`, 1,024 bytes) with
/// every byte written as three characters. A longer one counts as refused, and
/// so does a bookmark over [`MAX_URL_BYTES`].
pub const MAX_FILE_URL_BYTES: usize = 4 * 1024;

/// What the owner window does with each event, on the main thread: the
/// runner sends it down the window's channel.
pub type AppEventSink = Box<dyn FnMut(AppEvent)>;

/// Where the route stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The owner's setup has not run: events wait (the launch buffer).
    Launching,
    /// The owner takes app events: each waits for the executor's pass.
    Ready,
    /// The owner registered no handler: events are dropped.
    NoTaker,
    /// The exit has begun: events are dropped with a warning.
    Closed,
}

/// The route's state, under its lock.
#[derive(Debug)]
struct State {
    phase: Phase,
    /// The events waiting, in arrival order: the launch buffer before
    /// `ready`, the pass's after.
    events: VecDeque<AppEvent>,
    /// Events dropped at the bound.
    dropped: u64,
    /// The bound's warning was logged (once per run).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "read by `push`"))]
    warned_full: bool,
    /// Events dropped in this phase with no taker, or after the exit
    /// began: the first of each is warned of.
    refused: u64,
}

/// The route's shared part.
struct Shared {
    state: Mutex<State>,
    /// Events wait for the executor's pass: set on the first push after a
    /// take, under the lock, so one wake covers a burst; the pass reads it
    /// without the lock.
    queued: AtomicBool,
    /// The process executor's wake.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "read by `push`"))]
    wake: Arc<dyn ImeWake>,
}

/// The route's thread-safe side, where the Apple Event target appends: on
/// the main thread for an event from another process, on the sending
/// thread for one the process sends itself.
#[derive(Clone)]
pub(crate) struct AppEventRoute {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for AppEventRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.shared.state.lock();
        f.debug_struct("AppEventRoute")
            .field("phase", &state.phase)
            .field("waiting", &state.events.len())
            .field("dropped", &state.dropped)
            .field("refused", &state.refused)
            .finish_non_exhaustive()
    }
}

impl AppEventRoute {
    fn new(wake: Arc<dyn ImeWake>) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    phase: Phase::Launching,
                    events: VecDeque::new(),
                    dropped: 0,
                    warned_full: false,
                    refused: 0,
                }),
                queued: AtomicBool::new(false),
                wake,
            }),
        }
    }

    /// Any thread: append `event` (within the limits), or drop it as the
    /// route's phase says. Once the owner takes app events, the first
    /// event after a pass signals the process executor.
    #[cfg_attr(
        not(target_os = "macos"),
        allow(dead_code, reason = "only the macOS Apple Event target pushes")
    )]
    pub(crate) fn push(&self, event: AppEvent) {
        let Some(event) = limited(event) else {
            return;
        };
        let mut state = self.shared.state.lock();
        if matches!(state.phase, Phase::Closed | Phase::NoTaker) {
            // Any app or page can send them: a warning for the first only.
            state.refused += 1;
            let (phase, first) = (state.phase, state.refused == 1);
            drop(state);
            let event = kind(&event);
            match (phase, first) {
                (Phase::Closed, true) => tracing::warn!(
                    event,
                    "an app event arrived after the exit began: dropped (later ones too, logged at debug)"
                ),
                (_, true) => tracing::warn!(
                    event,
                    "an app event dropped: the app takes no app events (no `on_app_event` handler; \
                     later ones are dropped too, logged at debug)"
                ),
                (_, false) => tracing::debug!(event, "an app event dropped (no taker, or exiting)"),
            }
            return;
        }
        if state.events.len() >= EVENT_BOUND {
            state.dropped += 1;
            let first = !std::mem::replace(&mut state.warned_full, true);
            drop(state);
            if first {
                tracing::warn!(
                    bound = EVENT_BOUND,
                    event = kind(&event),
                    "app events past the bound are dropped and counted (logged once)"
                );
            }
            return;
        }
        state.events.push_back(event);
        let wake = state.phase == Phase::Ready && !self.shared.queued.swap(true, Ordering::Release);
        drop(state);
        if wake {
            self.shared.wake.wake();
        }
    }
}

/// `event` within the route's limits, or `None` (logged) when it has
/// nothing left to carry.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "called by `push`")
)]
fn limited(event: AppEvent) -> Option<AppEvent> {
    match event {
        AppEvent::OpenUrl(url) if url.len() > MAX_URL_BYTES => {
            tracing::warn!(
                bytes = url.len(),
                limit = MAX_URL_BYTES,
                "an app event's URL is over the limit: dropped"
            );
            None
        }
        AppEvent::OpenFiles(files) if files.files.is_empty() && files.refused == 0 => {
            tracing::debug!("an open-documents event with no files: dropped");
            None
        }
        AppEvent::OpenFiles(mut files) if files.files.len() > MAX_FILES => {
            let listed = files.files.len();
            tracing::warn!(
                listed,
                kept = MAX_FILES,
                "an open-documents event lists more files than the limit: the first are kept"
            );
            files.files.truncate(MAX_FILES);
            let cut = u32::try_from(listed - MAX_FILES).unwrap_or(u32::MAX);
            files.refused = files.refused.saturating_add(cut);
            Some(AppEvent::OpenFiles(files))
        }
        event => Some(event),
    }
}

/// `event`'s kind, for a log line that must not carry the URL (it may hold
/// a token).
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "called by `push`")
)]
const fn kind(event: &AppEvent) -> &'static str {
    match event {
        AppEvent::OpenUrl(_) => "open url",
        AppEvent::OpenFiles(_) => "open files",
    }
}

/// The route's main-thread side, held by the process executor
/// ([`super::host_seam::ProcessExecutor::app_events`]): the owner's sink,
/// and the pass that feeds it.
pub struct AppEvents {
    route: AppEventRoute,
    /// The owner window's sink, from [`Self::ready`] to [`Self::close`].
    sink: RefCell<Option<AppEventSink>>,
    /// The pass's take, swapped with the waiting events so both keep their
    /// room.
    taken: RefCell<VecDeque<AppEvent>>,
}

impl std::fmt::Debug for AppEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppEvents")
            .field("route", &self.route)
            .field("sink", &self.sink.try_borrow().map(|sink| sink.is_some()))
            .finish_non_exhaustive()
    }
}

impl AppEvents {
    /// A route that signals `wake` (the process executor's) once the owner
    /// takes app events.
    pub(crate) fn new(wake: Arc<dyn ImeWake>) -> Self {
        Self {
            route: AppEventRoute::new(wake),
            sink: RefCell::new(None),
            taken: RefCell::new(VecDeque::new()),
        }
    }

    /// The route's thread-safe side, where the target pushes (the tests
    /// push there directly).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn route(&self) -> &AppEventRoute {
        &self.route
    }

    /// The owner window's setup has run (on the main thread, before the
    /// window shows): with a `sink` (its setup registered a handler), the
    /// events held so far go to it now, in arrival order, and later ones at
    /// the executor's passes; with none, they are dropped with one warning,
    /// and so is every later one. Only the first call counts, and none
    /// after [`Self::close`].
    pub fn ready(&self, sink: Option<AppEventSink>) {
        let (held, dropped) = {
            let mut state = self.route.shared.state.lock();
            if state.phase != Phase::Launching {
                return;
            }
            state.phase = if sink.is_some() {
                Phase::Ready
            } else {
                Phase::NoTaker
            };
            (std::mem::take(&mut state.events), state.dropped)
        };
        let Some(mut sink) = sink else {
            if !held.is_empty() || dropped > 0 {
                tracing::warn!(
                    held = held.len(),
                    dropped,
                    "the app takes no app events (no `on_app_event` handler by the end of its \
                     setup): the launch's app events are dropped, and so are later ones"
                );
            }
            return;
        };
        for event in held {
            deliver(&mut sink, event);
        }
        // Free: a pass borrows the slot only once the phase is `Ready`,
        // and only this call, once, leaves `Launching`.
        let slot = self.sink.try_borrow_mut();
        debug_assert!(slot.is_ok(), "the sink's slot is free at ready");
        if let Ok(mut slot) = slot {
            *slot = Some(sink);
        }
    }

    /// The exit has begun (on the main thread): events still waiting are
    /// dropped (with a warning), so is every later one, and the sink drops
    /// here. Idempotent.
    pub fn close(&self) {
        let waiting = {
            let mut state = self.route.shared.state.lock();
            if state.phase == Phase::Closed {
                return;
            }
            state.phase = Phase::Closed;
            state.refused = 0;
            self.route.shared.queued.store(false, Ordering::Relaxed);
            std::mem::take(&mut state.events)
        };
        if !waiting.is_empty() {
            tracing::warn!(
                waiting = waiting.len(),
                "app events not yet delivered when the exit began: dropped"
            );
        }
        drop(waiting);
        let sink = self
            .sink
            .try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.take());
        drop(sink);
    }

    /// The events dropped at the bound so far ([`EVENT_BOUND`]).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.route.shared.state.lock().dropped
    }

    /// The process executor's pass (main thread): the events waiting go to
    /// the sink, in arrival order. One atomic load while none waits.
    pub(crate) fn pump(&self) {
        if !self.route.shared.queued.load(Ordering::Acquire) {
            return;
        }
        let (Ok(mut taken), Ok(mut sink)) =
            (self.taken.try_borrow_mut(), self.sink.try_borrow_mut())
        else {
            // A pass inside the sink (it cannot run one): the outer pass
            // delivers.
            return;
        };
        {
            let mut state = self.route.shared.state.lock();
            self.route.shared.queued.store(false, Ordering::Relaxed);
            std::mem::swap(&mut state.events, &mut *taken);
        }
        for event in taken.drain(..) {
            match sink.as_mut() {
                Some(sink) => deliver(sink, event),
                None => drop(event),
            }
        }
    }
}

/// Hand `event` to `sink`. A panic in it is caught and logged: it runs in
/// the executor's run-loop callback or the runner's setup, where an unwind
/// would abort; the event is lost. The panic's payload drops inside a catch
/// of its own ([`drop_payload`]): the run goes on, so a forgotten payload
/// would leak for the rest of it.
fn deliver(sink: &mut AppEventSink, event: AppEvent) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| sink(event))) {
        drop_payload(payload);
        tracing::error!("the app event sink panicked; the event is lost");
    }
}

/// The route's hold on the app's Apple Events while it lives
/// ([`AppEvents::install`]). Dropping it, on the main thread, removes the
/// handlers and the launch observer.
pub struct InstalledAppEvents {
    #[cfg(target_os = "macos")]
    _mac: mac::Installed,
}

impl std::fmt::Debug for InstalledAppEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstalledAppEvents").finish_non_exhaustive()
    }
}

impl AppEvents {
    /// Send the GetURL and open-documents Apple Events to this route while
    /// the returned guard lives. Call it on the main thread directly before
    /// the event loop runs, so a link that launches the app is caught; the
    /// install also sets the open-documents handler again as AppKit
    /// finishes launching (module doc).
    ///
    /// `None` off the main thread, off macOS (the OS sends no such events
    /// here), and while another route is installed: the events are the
    /// process's, so one route holds them at a time.
    #[must_use]
    pub fn install(&self) -> Option<InstalledAppEvents> {
        #[cfg(target_os = "macos")]
        {
            mac::Installed::new(self.route.clone()).map(|mac| InstalledAppEvents { _mac: mac })
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::NonNull;
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

    use block2_06::RcBlock;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
    use objc2_06::{AnyThread, MainThreadMarker, class, define_class, msg_send, sel};
    use objc2_app_kit_03::NSApplicationWillFinishLaunchingNotification;
    use objc2_foundation_03::{
        NSAppleEventManager, NSError, NSNotification, NSNotificationCenter, NSObject, NSString,
        NSURL,
    };

    use super::{
        AppEvent, AppEventRoute, MAX_FILE_URL_BYTES, MAX_FILES, MAX_URL_BYTES, drop_payload,
    };
    use crate::file_url::{Folders, alias_url, files_of};
    use crate::ns_string::utf8_of;

    /// `typeAEList`: a list, also one with nothing in it.
    const LIST: u32 = u32::from_be_bytes(*b"list");
    /// `typeFileURL`: the bytes of a URL.
    const FILE_URL: u32 = u32::from_be_bytes(*b"furl");
    /// `typeBookmarkData`: a bookmark.
    const BOOKMARK: u32 = u32::from_be_bytes(*b"bmrk");
    /// `typeAlias`: an alias record, the bookmark of earlier days.
    const ALIAS: u32 = u32::from_be_bytes(*b"alis");
    /// `typeNull`: a descriptor of nothing.
    const NOTHING: u32 = u32::from_be_bytes(*b"null");
    /// `kInternetEventClass` and `kAEGetURL`, both `'GURL'`.
    pub(super) const GET_URL: (u32, u32) =
        (u32::from_be_bytes(*b"GURL"), u32::from_be_bytes(*b"GURL"));
    /// `kCoreEventClass` `'aevt'` and `kAEOpenDocuments` `'odoc'`.
    pub(super) const OPEN_DOCUMENTS: (u32, u32) =
        (u32::from_be_bytes(*b"aevt"), u32::from_be_bytes(*b"odoc"));
    /// `keyDirectObject`, `'----'`: the URL string, or the list of files.
    const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

    /// The live route, if one is installed: set by its install, taken by its
    /// drop. A handler clones it under the lock and pushes after.
    static ACTIVE: Mutex<Option<AppEventRoute>> = Mutex::new(None);

    /// [`ACTIVE`], locked; a poisoned lock is taken as it is (nothing
    /// under it can be left half written).
    fn active() -> MutexGuard<'static, Option<AppEventRoute>> {
        ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements. The target has
        // no state: its two methods read the event they are given, keep
        // nothing of it, and push to the live route.
        #[unsafe(super(NSObject))]
        #[name = "KuiAppEventTarget"]
        pub(super) struct AppEventTarget;

        unsafe impl NSObjectProtocol for AppEventTarget {}

        impl AppEventTarget {
            /// The GetURL Apple Event. The reply is left as it is: no error.
            #[unsafe(method(handleGetURLEvent:withReplyEvent:))]
            fn get_url(&self, event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
                receive(event, read_url);
            }

            /// The open-documents Apple Event. The reply is left as it is.
            #[unsafe(method(handleOpenDocumentsEvent:withReplyEvent:))]
            fn open_documents(&self, event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
                receive(event, read_files);
            }
        }
    );

    /// Read `event` with `read` and push what it holds to the live route,
    /// if any, inside an autorelease pool (a self-sent event runs on the
    /// sending thread, which may have none). A panic is caught and logged:
    /// unwinding on through the Apple Event Manager's frames is not
    /// defined. Its payload drops inside a catch of its own
    /// ([`drop_payload`]), so a payload whose drop panics does not unwind
    /// either.
    fn receive(event: Option<&AnyObject>, read: fn(&AnyObject) -> Option<AppEvent>) {
        let Some(route) = active().clone() else {
            return;
        };
        let caught = catch_unwind(AssertUnwindSafe(|| {
            autoreleasepool(|_| {
                if let Some(event) = event.and_then(read) {
                    route.push(event);
                }
            });
        }));
        if let Err(payload) = caught {
            drop_payload(payload);
            tracing::error!("reading an app's Apple Event panicked; the event is lost");
        }
    }

    /// The event's direct object, if it has one.
    fn direct_object(event: &AnyObject) -> Option<Retained<AnyObject>> {
        // SAFETY: AppKit passes the event as an `NSAppleEventDescriptor`,
        // which answers this selector: a keyword (an `AEKeyword`, `u32`)
        // in, a descriptor or nil out. A caller that passed something else
        // is refused by the check.
        unsafe {
            let responds: bool =
                msg_send![event, respondsToSelector: sel!(paramDescriptorForKeyword:)];
            if !responds {
                return None;
            }
            msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT]
        }
    }

    /// The GetURL event's URL: its direct object's string, at most
    /// [`MAX_URL_BYTES`] (a longer one is dropped here, before it is
    /// copied). An empty string, or one with no UTF-8 form (a lone UTF-16
    /// surrogate, which a raw Apple Event can carry), is nothing: read
    /// through [`utf8_of`], which never converts it.
    fn read_url(event: &AnyObject) -> Option<AppEvent> {
        let direct = direct_object(event)?;
        // SAFETY: a descriptor's `stringValue`: no argument, a string or
        // nil (coerced from the descriptor's text).
        let string: Option<Retained<NSString>> = unsafe { msg_send![&*direct, stringValue] };
        let string = string?;
        // Its UTF-8 length, counted with no copy (0 for a string with no
        // UTF-8 form, which the read below turns away).
        let bytes = string.len();
        if bytes > MAX_URL_BYTES {
            tracing::warn!(
                bytes,
                limit = MAX_URL_BYTES,
                "an app event's URL is over the limit: dropped"
            );
            return None;
        }
        let Some(url) = utf8_of(&string, str::to_owned) else {
            tracing::debug!("an app event's URL is empty or has no UTF-8 form: dropped");
            return None;
        };
        Some(AppEvent::OpenUrl(url))
    }

    /// The open-documents event's files: each item of its direct object's
    /// list, or the direct object itself when it is no list. At most
    /// [`MAX_FILES`] items are read (a longer list is cut here, with a
    /// warning naming its length, and the rest are refused). A list of
    /// nothing gives nothing, not even something refused.
    fn read_files(event: &AnyObject) -> Option<AppEvent> {
        let direct = direct_object(event)?;
        // SAFETY: a descriptor's `numberOfItems` and `descriptorType`: no
        // argument, an `NSInteger` (0 for a descriptor that is not a list)
        // and a `DescType` (a `u32` code).
        let (count, kind): (isize, u32) = unsafe {
            (
                msg_send![&*direct, numberOfItems],
                msg_send![&*direct, descriptorType],
            )
        };
        // By its type, not its count: a script's description of a file has
        // parts, and is one item all the same.
        if kind != LIST && kind != NOTHING {
            let files = files_of([url_in(&direct)], Folders::Refused);
            return Some(AppEvent::OpenFiles(files));
        }
        let listed = usize::try_from(count).unwrap_or(0);
        if listed > MAX_FILES {
            tracing::warn!(
                listed,
                kept = MAX_FILES,
                "an open-documents event lists more files than the limit: the first are kept"
            );
        }
        let items = (1..=listed.min(MAX_FILES)).map(|index| {
            // SAFETY: `descriptorAtIndex:` takes a 1-based `NSInteger`
            // within `numberOfItems`, and returns a descriptor or nil.
            let item: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*direct, descriptorAtIndex: index as isize] };
            url_in(&*item?)
        });
        let mut files = files_of(items, Folders::Refused);
        let unread = u32::try_from(listed.saturating_sub(MAX_FILES)).unwrap_or(u32::MAX);
        files.refused = files.refused.saturating_add(unread);
        Some(AppEvent::OpenFiles(files))
    }

    /// The URL in `item`, of whatever kind: the item may hold a web address.
    /// `None` when it holds none, or none that can be found now.
    ///
    /// The item is asked by its type and not simply for its file, since any
    /// program may send one:
    ///
    /// - The system makes a file of a text as well, read as an old path with
    ///   colons: "no file" would be the file `/no file`, which nobody sent.
    /// - To find a bookmark's file it mounts a disk image or a server that is
    ///   not there, on this thread.
    /// - Aliases are read here ([`alias_url`]): the system's reader is not
    ///   given data from other programs.
    ///
    /// One wait is left: for a bookmark's file on a server that is mounted and
    /// no longer answers.
    fn url_in(item: &AnyObject) -> Option<Retained<NSURL>> {
        // SAFETY: a descriptor's `descriptorType` and `data`: no argument, a
        // `DescType` (a `u32` code), and its bytes, an `NSData`.
        let (kind, data): (u32, Option<Retained<AnyObject>>) =
            unsafe { (msg_send![item, descriptorType], msg_send![item, data]) };
        let data = data?;
        let bytes = bytes_of(&data);
        match kind {
            // SAFETY: a descriptor's `fileURLValue` (macOS 10.11): no
            // argument, a URL or nil. Of this type it reads the bytes as a
            // URL, and no disk. A long one takes long: 48 ms for each MB.
            FILE_URL if bytes.len() <= MAX_FILE_URL_BYTES => unsafe {
                msg_send![item, fileURLValue]
            },
            BOOKMARK if bytes.len() <= MAX_URL_BYTES && bytes.starts_with(b"book") => {
                bookmarked(&data)
            }
            ALIAS => alias_url(bytes),
            _ => None,
        }
    }

    /// What `data`, an `NSData` that nothing changes, holds.
    fn bytes_of(data: &AnyObject) -> &[u8] {
        // SAFETY: an `NSData`'s `length` and `bytes`: no arguments, an
        // `NSUInteger` and where that many bytes start (or NULL for none),
        // which live as long as the data, borrowed here.
        unsafe {
            let length: usize = msg_send![data, length];
            let bytes: *const c_void = msg_send![data, bytes];
            if bytes.is_null() {
                return &[];
            }
            std::slice::from_raw_parts(bytes.cast::<u8>(), length)
        }
    }

    /// Where the file of the bookmark `data` is, if it can be found without
    /// mounting a volume and without asking the person anything.
    fn bookmarked(data: &AnyObject) -> Option<Retained<NSURL>> {
        /// `NSURLBookmarkResolutionWithoutUI` and `..WithoutMounting`.
        const QUIET: usize = (1 << 8) | (1 << 9);
        // SAFETY: Foundation's class method, with its signature: an `NSData`
        // of any bytes, options (an `NSUInteger`), no base URL and no wish
        // for the two results in, a URL or nil out.
        unsafe {
            msg_send![
                class!(NSURL),
                URLByResolvingBookmarkData: data,
                options: QUIET,
                relativeToURL: None::<&NSURL>,
                bookmarkDataIsStale: std::ptr::null_mut::<Bool>(),
                error: None::<&mut Option<Retained<NSError>>>
            ]
        }
    }

    /// The process's one target, made on the first install and never
    /// released.
    struct Immortal(Retained<AppEventTarget>);

    // SAFETY: the target has no state, and its methods read only `ACTIVE`,
    // under its lock; NSObject's reference count is atomic. It is never
    // released, so the manager's unretained references to it hold on every
    // thread for the process's life.
    unsafe impl Send for Immortal {}
    // SAFETY: as above.
    unsafe impl Sync for Immortal {}

    static TARGET: OnceLock<Immortal> = OnceLock::new();

    impl AppEventTarget {
        /// The process's target.
        pub(super) fn shared() -> &'static Self {
            &TARGET
                .get_or_init(|| {
                    let this = Self::alloc().set_ivars(());
                    // SAFETY: NSObject's initializer on a fresh allocation.
                    Immortal(unsafe { msg_send![super(this), init] })
                })
                .0
        }

        /// Handle the GetURL event.
        fn register_get_url(&self) {
            self.register(sel!(handleGetURLEvent:withReplyEvent:), GET_URL);
        }

        /// Handle the open-documents event, in AppKit's place.
        fn register_open_documents(&self) {
            self.register(
                sel!(handleOpenDocumentsEvent:withReplyEvent:),
                OPEN_DOCUMENTS,
            );
        }

        fn register(&self, selector: objc2_06::runtime::Sel, (class, id): (u32, u32)) {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            // SAFETY: the handler is this object, which implements the
            // selector with the handler signature (two descriptors, no
            // return); the class and id are `AEEventClass` and `AEEventID`
            // (`FourCharCode`, a `u32`). The manager does not retain the
            // handler, which is never released.
            unsafe {
                let _: () = msg_send![
                    &*manager,
                    setEventHandler: self,
                    andSelector: selector,
                    forEventClass: class,
                    andEventID: id
                ];
            }
        }

        /// Remove the handlers [`Self::register_get_url`] and
        /// [`Self::register_open_documents`] set.
        fn unregister() {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            for (class, id) in [GET_URL, OPEN_DOCUMENTS] {
                // SAFETY: the class and id are `FourCharCode`s, as above.
                unsafe {
                    let _: () = msg_send![
                        &*manager,
                        removeEventHandlerForEventClass: class,
                        andEventID: id
                    ];
                }
            }
        }
    }

    /// The live route's hold on the events. Its drop removes the handlers
    /// and the observer, and drops the route's clone.
    pub(super) struct Installed {
        /// The launch observer's token.
        observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
        /// The thread it was made on, which also keeps it there.
        _main: MainThreadMarker,
    }

    impl Installed {
        pub(super) fn new(route: AppEventRoute) -> Option<Self> {
            let main = MainThreadMarker::new()?;
            {
                let mut active = active();
                if active.is_some() {
                    return None;
                }
                *active = Some(route);
            }
            let target = AppEventTarget::shared();
            target.register_get_url();
            target.register_open_documents();
            let observer = observe_launch();
            Some(Self {
                observer,
                _main: main,
            })
        }
    }

    /// Observe `NSApplicationWillFinishLaunchingNotification`, which AppKit
    /// posts after it has set its own open-documents handler and before it
    /// handles the launch's events: set ours again then (module doc). It
    /// runs where the notification posts (the main thread, once per
    /// process); a later post would only set the same handler again.
    fn observe_launch() -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
        let block = RcBlock::new(|_: NonNull<NSNotification>| {
            if active().is_some() {
                AppEventTarget::shared().register_open_documents();
            }
        });
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: AppKit's immutable notification name; with no queue the
        // block runs where the notification posts; it captures nothing, and
        // the center copies it.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillFinishLaunchingNotification),
                None,
                None,
                &block,
            )
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            let center = NSNotificationCenter::defaultCenter();
            // SAFETY: the token this center returned.
            unsafe { center.removeObserver(self.observer.as_ref()) };
            AppEventTarget::unregister();
            // Taken under the lock and dropped after it.
            let route = active().take();
            drop(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use kui_types::files::FileRef;

    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// Counts the wakes the route sends.
    #[derive(Default)]
    struct Wakes(AtomicUsize);

    impl ImeWake for Wakes {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Wakes {
        fn count(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
    }

    type Seen = std::rc::Rc<RefCell<Vec<AppEvent>>>;

    /// A route. On macOS it first holds every log line's interest
    /// ([`crate::testing::hold_interest`]), so a line this test
    /// reaches first is not missed by a sibling's capture (F-866).
    fn route() -> (AppEvents, Arc<Wakes>) {
        #[cfg(target_os = "macos")]
        crate::testing::hold_interest();
        let wakes = Arc::new(Wakes::default());
        (
            AppEvents::new(Arc::clone(&wakes) as Arc<dyn ImeWake>),
            wakes,
        )
    }

    fn sink(seen: &Seen) -> AppEventSink {
        let seen = std::rc::Rc::clone(seen);
        Box::new(move |event| seen.borrow_mut().push(event))
    }

    fn url(n: usize) -> AppEvent {
        AppEvent::OpenUrl(format!("kuiproof://n/{n}"))
    }

    /// Before `ready` the route holds what arrives, in order, and wakes no
    /// one; `ready` hands it over at once, in order; after it each event
    /// waits for a pass, and a burst wakes once.
    #[test]
    fn the_launch_buffer_keeps_order_and_ready_flushes_it() {
        let (events, wakes) = route();
        let seen = Seen::default();
        events.route().push(url(1));
        events
            .route()
            .push(AppEvent::OpenFiles(Files::from_iter([FileRef::at(
                "/a/b.csv",
            )])));
        events.route().push(url(2));
        events.pump();
        assert_eq!(wakes.count(), 0, "nothing to deliver before ready");
        assert!(seen.borrow().is_empty());

        events.ready(Some(sink(&seen)));
        assert_eq!(
            *seen.borrow(),
            [
                url(1),
                AppEvent::OpenFiles(Files::from_iter([FileRef::at("/a/b.csv")])),
                url(2)
            ],
            "flushed at ready, in arrival order, with no pass"
        );
        assert_eq!(wakes.count(), 0, "ready flushes on its own thread");

        events.route().push(url(3));
        events.route().push(url(4));
        assert_eq!(wakes.count(), 1, "one wake for a burst");
        assert_eq!(
            seen.borrow().len(),
            3,
            "after ready, an event waits for the pass"
        );
        events.pump();
        assert_eq!(seen.borrow()[3..], [url(3), url(4)]);
        events.route().push(url(5));
        assert_eq!(wakes.count(), 2, "the next event after a pass wakes again");
        events.pump();
        events.pump();
        assert_eq!(
            seen.borrow().len(),
            6,
            "a pass with none waiting delivers nothing"
        );
        assert_eq!(events.dropped(), 0);
    }

    /// The launch buffer holds [`EVENT_BOUND`] events: the next ones are
    /// dropped and counted, the held ones keep their order; the same bound
    /// holds for events waiting for a pass after `ready`.
    #[test]
    fn the_bound_drops_and_counts_the_rest() {
        let (events, _) = route();
        let seen = Seen::default();
        for n in 0..EVENT_BOUND + 3 {
            events.route().push(url(n));
        }
        assert_eq!(events.dropped(), 3, "the 33rd and after are counted");
        events.ready(Some(sink(&seen)));
        let expected: Vec<_> = (0..EVENT_BOUND).map(url).collect();
        assert_eq!(*seen.borrow(), expected, "the first 32, in order");

        for n in 0..=EVENT_BOUND {
            events.route().push(url(100 + n));
        }
        assert_eq!(events.dropped(), 4, "the same bound before a pass");
        events.pump();
        assert_eq!(seen.borrow().len(), 2 * EVENT_BOUND);
        events.route().push(url(200));
        events.pump();
        assert_eq!(
            seen.borrow().last(),
            Some(&url(200)),
            "room again after the pass"
        );
    }

    /// A URL over [`MAX_URL_BYTES`] is dropped (one at the limit is kept);
    /// a file list keeps its first [`MAX_FILES`] files and counts the rest;
    /// an empty one is dropped, but one that holds only what was refused
    /// arrives, so that the app can say so; the same before and after
    /// `ready`.
    #[test]
    fn the_length_caps_hold_at_launch_and_after() {
        let (events, _) = route();
        let seen = Seen::default();
        let at_limit = format!("kuiproof://{}", "a".repeat(MAX_URL_BYTES - 11));
        assert_eq!(at_limit.len(), MAX_URL_BYTES);
        let over = format!("{at_limit}b");
        let many: Files = (0..MAX_FILES + 5)
            .map(|n| FileRef::at(format!("/f/{n}")))
            .collect();
        let many = Files { refused: 2, ..many };
        let refused = Files {
            files: Vec::new(),
            refused: 1,
        };
        for _ in 0..2 {
            events.route().push(AppEvent::OpenUrl(over.clone()));
            events.route().push(AppEvent::OpenUrl(at_limit.clone()));
            events.route().push(AppEvent::OpenFiles(many.clone()));
            events.route().push(AppEvent::OpenFiles(Files::default()));
            events.route().push(AppEvent::OpenFiles(refused.clone()));
            if seen.borrow().is_empty() {
                events.ready(Some(sink(&seen)));
            } else {
                events.pump();
            }
        }
        let kept = AppEvent::OpenFiles(Files {
            files: many.files[..MAX_FILES].to_vec(),
            refused: 2 + 5,
        });
        let refused = AppEvent::OpenFiles(refused);
        assert_eq!(
            *seen.borrow(),
            [
                AppEvent::OpenUrl(at_limit.clone()),
                kept.clone(),
                refused.clone(),
                AppEvent::OpenUrl(at_limit),
                kept,
                refused,
            ]
        );
        assert_eq!(events.dropped(), 0, "a cap is not the bound");
    }

    /// No handler by the end of setup: the held events and every later one
    /// are dropped, and nothing wakes; `ready` counts once.
    #[test]
    fn no_handler_drops_the_held_events_and_later_ones() {
        let (events, wakes) = route();
        let seen = Seen::default();
        events.route().push(url(1));
        events.ready(None);
        events.route().push(url(2));
        events.route().push(url(3));
        assert_eq!(refused(&events), 2, "each later one counted (one warning)");
        events.ready(Some(sink(&seen)));
        events.pump();
        assert!(seen.borrow().is_empty(), "a later ready changes nothing");
        assert_eq!(wakes.count(), 0);
        events.close();
        assert_eq!(refused(&events), 0, "the exit's are counted apart");
        events.route().push(url(4));
        assert_eq!(refused(&events), 1);
    }

    fn refused(events: &AppEvents) -> u64 {
        events.route.shared.state.lock().refused
    }

    /// After the exit has begun: what waits is dropped, later events are
    /// dropped and wake no one, the sink is dropped, and `ready` does
    /// nothing; a close before `ready` drops the launch buffer.
    #[test]
    fn after_close_events_are_dropped_and_the_sink_goes() {
        let (events, wakes) = route();
        let seen = Seen::default();
        events.ready(Some(sink(&seen)));
        events.route().push(url(1));
        assert_eq!(wakes.count(), 1);
        events.close();
        assert_eq!(
            std::rc::Rc::strong_count(&seen),
            1,
            "the sink dropped at close"
        );
        events.route().push(url(2));
        events.pump();
        assert!(seen.borrow().is_empty(), "the waiting event was dropped");
        assert_eq!(wakes.count(), 1, "no wake after close");
        events.close();

        let (early, wakes) = route();
        early.route().push(url(3));
        early.close();
        early.ready(Some(sink(&seen)));
        early.pump();
        assert!(seen.borrow().is_empty(), "closed before ready");
        assert_eq!(wakes.count(), 0);
    }

    /// A panicking sink loses its event, and the pass goes on to the next.
    #[test]
    fn a_panicking_sink_loses_one_event_only() {
        let (events, _) = route();
        let seen = Seen::default();
        let into = std::rc::Rc::clone(&seen);
        events.ready(Some(Box::new(move |event| {
            assert!(event != url(1), "the planted panic");
            into.borrow_mut().push(event);
        })));
        events.route().push(url(1));
        events.route().push(url(2));
        events.pump();
        assert_eq!(*seen.borrow(), [url(2)]);
    }

    /// A panicking sink's payload is dropped, not leaked for the rest of
    /// the run, and one whose own drop panics does not unwind out of the
    /// pass either: the events after them still go.
    #[test]
    fn a_panicking_sinks_payload_drops_inside_a_catch() {
        struct Payload(Arc<AtomicUsize>, bool);

        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                assert!(!self.1, "the planted panic in a payload's drop");
            }
        }

        let (events, _) = route();
        let drops = Arc::new(AtomicUsize::new(0));
        let seen = Seen::default();
        let (into, payloads) = (std::rc::Rc::clone(&seen), Arc::clone(&drops));
        events.ready(Some(Box::new(move |event| {
            for (n, panics_again) in [(1, false), (2, true)] {
                if event == url(n) {
                    std::panic::panic_any(Payload(Arc::clone(&payloads), panics_again));
                }
            }
            into.borrow_mut().push(event);
        })));
        for n in 1..=3 {
            events.route().push(url(n));
        }
        events.pump();
        assert_eq!(*seen.borrow(), [url(3)]);
        assert_eq!(drops.load(Ordering::Relaxed), 2, "both payloads dropped");
    }

    /// A pass inside the sink (a nested run loop under it) delivers
    /// nothing: the outer pass keeps the order. An event pushed meanwhile
    /// wakes the executor again and goes at the next pass, after those.
    #[test]
    fn a_pass_inside_the_sink_leaves_the_delivery_to_the_outer_one() {
        let (events, wakes) = route();
        let events = std::rc::Rc::new(events);
        let seen = Seen::default();
        let (into, inner) = (std::rc::Rc::clone(&seen), std::rc::Rc::downgrade(&events));
        events.ready(Some(Box::new(move |event| {
            let first = event == url(1);
            into.borrow_mut().push(event);
            if first && let Some(events) = inner.upgrade() {
                events.route().push(url(9));
                events.pump();
            }
        })));
        events.route().push(url(1));
        events.route().push(url(2));
        assert_eq!(wakes.count(), 1);
        events.pump();
        assert_eq!(*seen.borrow(), [url(1), url(2)], "the outer pass, in order");
        assert_eq!(wakes.count(), 2, "the push inside woke again");
        events.pump();
        assert_eq!(*seen.borrow(), [url(1), url(2), url(9)]);
        events.close();
    }

    /// Pushes from another thread, while the owner's passes run, arrive
    /// once each and in order, with no drop and a wake for each pass owed.
    #[test]
    fn pushes_from_another_thread_arrive_in_order() {
        const SENT: usize = 24;
        let (events, wakes) = route();
        let seen = Seen::default();
        events.ready(Some(sink(&seen)));
        let route = events.route().clone();
        let pusher = std::thread::spawn(move || {
            for n in 0..SENT {
                route.push(url(n));
                std::thread::yield_now();
            }
        });
        while !pusher.is_finished() {
            events.pump();
        }
        pusher.join().expect("the pusher");
        events.pump();
        assert_eq!(*seen.borrow(), (0..SENT).map(url).collect::<Vec<_>>());
        assert_eq!(events.dropped(), 0);
        assert!((1..=SENT).contains(&wakes.count()), "{}", wakes.count());
    }

    /// What the route logs: each warning once, and never a URL. (macOS
    /// only: the log capture is the macOS `ns_string` module's.)
    #[cfg(target_os = "macos")]
    mod logging {
        use super::*;

        /// A token no log line may carry: every URL in the logging tests holds
        /// it, as a sign-in callback's `code` would.
        const SENTINEL: &str = "SENTINEL-c0de-5ec7e7";

        fn secret_url(n: usize) -> AppEvent {
            AppEvent::OpenUrl(format!("kuiproof://signed-in?code={SENTINEL}&n={n}"))
        }

        /// `run` twice, on the sink's record it is given: its lines at WARN;
        /// then its lines at every level, and what the sink received then.
        /// Every line is caught though the sibling tests reach the same
        /// lines at the same time ([`route`],
        /// [`crate::testing::hold_interest`]; F-866).
        fn logged_twice(run: fn(&Seen)) -> (Vec<String>, Vec<String>, Vec<AppEvent>) {
            use crate::ns_string::testing::logged;
            let warned = logged(tracing::Level::WARN, || run(&Seen::default()));
            let seen = Seen::default();
            let all = logged(tracing::Level::TRACE, || run(&seen));
            let seen = seen.borrow().clone();
            (warned, all, seen)
        }

        /// Whether `lines` hold exactly the messages `expected`, in order.
        fn messages(lines: &[String], expected: &[&str]) -> bool {
            lines.len() == expected.len()
                && lines
                    .iter()
                    .zip(expected)
                    .all(|(line, message)| line.contains(message))
        }

        /// An owner with no handler: the bound warns once (5 dropped), the
        /// over-limit URL once, `ready` once for the launch's events, the first
        /// event refused after it once (the rest at debug), and the first after
        /// the exit began once (the rest at debug): five warnings. No line, at
        /// any level, carries a URL.
        #[test]
        fn the_route_warns_once_each_and_never_logs_a_url() {
            let (warned, all, _) = logged_twice(|_| {
                let (events, _) = route();
                for n in 0..EVENT_BOUND + 5 {
                    events.route().push(secret_url(n));
                }
                let over = format!("kuiproof://{SENTINEL}/{}", "a".repeat(MAX_URL_BYTES));
                events.route().push(AppEvent::OpenUrl(over));
                events.ready(None);
                for n in 0..3 {
                    events.route().push(secret_url(100 + n));
                }
                events.close();
                for n in 0..3 {
                    events.route().push(secret_url(200 + n));
                }
            });
            assert!(
                messages(
                    &warned,
                    &[
                        "app events past the bound are dropped",
                        "an app event's URL is over the limit",
                        "the app takes no app events (no `on_app_event` handler by the end",
                        "an app event dropped: the app takes no app events",
                        "an app event arrived after the exit began",
                    ]
                ),
                "{warned:#?}"
            );
            assert!(
                warned[2].contains(&format!("held={EVENT_BOUND}")),
                "{warned:#?}"
            );
            assert!(warned[2].contains("dropped=5"), "{warned:#?}");
            // A release build has no debug lines: the workspace's tracing
            // is `release_max_level_warn`.
            let debug_lines = if cfg!(debug_assertions) { 4 } else { 0 };
            assert_eq!(
                all.len(),
                warned.len() + debug_lines,
                "two debug lines each, in a debug build: {all:#?}"
            );
            assert!(all.iter().all(|line| !line.contains(SENTINEL)), "{all:#?}");
        }

        /// An owner with a handler: the bound warns once per run (a second
        /// overflow after a pass is silent), the exit's waiting events once,
        /// and the first event after the exit began once (the second at
        /// debug): three warnings. The sink got the URLs whole, so the token
        /// the logs lack was there to log.
        #[test]
        fn a_taking_owner_warns_once_each_and_never_logs_a_url() {
            let (warned, all, seen) = logged_twice(|seen| {
                let (events, _) = route();
                events.ready(Some(sink(seen)));
                for n in 0..EVENT_BOUND + 2 {
                    events.route().push(secret_url(n));
                }
                events.pump();
                for n in 0..EVENT_BOUND + 2 {
                    events.route().push(secret_url(100 + n));
                }
                events.close();
                for n in 0..2 {
                    events.route().push(secret_url(200 + n));
                }
            });
            assert!(
                messages(
                    &warned,
                    &[
                        "app events past the bound are dropped",
                        "app events not yet delivered when the exit began",
                        "an app event arrived after the exit began",
                    ]
                ),
                "{warned:#?}"
            );
            assert!(
                warned[1].contains(&format!("waiting={EVENT_BOUND}")),
                "{warned:#?}"
            );
            let debug_lines = usize::from(cfg!(debug_assertions));
            assert_eq!(
                all.len(),
                warned.len() + debug_lines,
                "one debug line, in a debug build: {all:#?}"
            );
            assert!(all.iter().all(|line| !line.contains(SENTINEL)), "{all:#?}");
            assert_eq!(seen.len(), EVENT_BOUND);
            assert!(
                seen.iter()
                    .all(|event| matches!(event, AppEvent::OpenUrl(url) if url.contains(SENTINEL))),
                "the control: the URLs carried the token"
            );
        }
    }

    /// The route is shared across threads; the events cross them.
    #[test]
    fn the_route_is_send_and_sync() {
        fn shared<T: Send + Sync>() {}
        fn sent<T: Send>() {}
        shared::<AppEventRoute>();
        sent::<AppEvent>();
    }

    /// The target answers the two handler selectors, and no other of
    /// AppKit's; the codes are AppKit's four-character codes, big-endian.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_target_answers_the_two_events() {
        use objc2_06::runtime::NSObjectProtocol as _;
        use objc2_06::sel;

        let target = mac::AppEventTarget::shared();
        assert!(target.respondsToSelector(sel!(handleGetURLEvent:withReplyEvent:)));
        assert!(target.respondsToSelector(sel!(handleOpenDocumentsEvent:withReplyEvent:)));
        assert!(!target.respondsToSelector(sel!(handleQuitEvent:withReplyEvent:)));
        assert_eq!(mac::GET_URL, (0x4755_524c, 0x4755_524c));
        assert_eq!(mac::OPEN_DOCUMENTS, (0x6165_7674, 0x6f64_6f63));
    }

    /// Off the main thread there is no install. (A thread of its own:
    /// libtest runs a test on the main thread when it runs one at a time.)
    #[test]
    fn the_install_needs_the_main_thread() {
        let off_main = std::thread::spawn(|| {
            let (events, _) = route();
            events.install().is_none()
        });
        assert!(off_main.join().expect("the thread ran"));
    }
}
