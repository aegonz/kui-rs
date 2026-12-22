//! What a window opens with of the OS's locale facts, on a test's own
//! locale reader: the window waits for the start read once, bounded,
//! before the app's setup, so setup and the first frame both write the
//! user's formats and nothing shows a wrong one first; past the bound (a
//! read that hangs) it opens on the ASCII formats, and the read, when it
//! comes, reaches the handlers, the text they redo and the nodes in one
//! frame; and after it opened, a window never waits on the reader.
//!
//! No check reads the clock below a minute but the bound's own test, which
//! reads its injected bound as a lower bound: each wait polls a state the
//! code under test sets, with a generous cap in counted time
//! ([`counted`]), which a stop of the test run does not use up.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_app::{LocaleCx, SetupCx};
use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::phase::{Body, Config, MeasureCx, Rd, StateId, lane};
use kui_frame::counted;
use kui_host::app::locale_route::{LocaleKinds, LocaleReads, LocaleRoute, ZoneKey};
use kui_locale::{
    CivilDate, CivilDateTime, Currency, DateForm, Fixed, Fmt, Locale, LocaleFacts, date,
};

const BERLIN: ZoneKey = ZoneKey { name: 1, rules: 10 };

/// A take that is not freed waits this long: well past any check below.
const BOUND: Duration = Duration::from_mins(2);

/// What the texts below read in the ASCII locale on [`day`] 17, and in the
/// de_DE capture.
const ASCII: &str = "EUR 1,234.56 on 17 Dec 2026";
const GERMAN: &str = "1.234,56\u{a0}€ on 17.12.2026";

kui_core::state! {
    /// Text the app's setup formats and keeps, outside a phase.
    struct Kept { text: Local<String> }
}

fn day(day: u8) -> CivilDate {
    CivilDate::new(2026, 12, day).expect("a date")
}

fn captured(id: &str) -> Locale {
    Locale::from_raw(&kui_locale::testing::fixture(id).raw).0
}

/// An amount and a date, as an app shows them in `locale`.
fn text(locale: &Locale, today: CivilDate) -> String {
    let amount = Fmt::money(Fixed::new(123_456, 2), Currency::code(*b"EUR")).figure(locale);
    let at = CivilDateTime::new(today, 0, 0, 0, 0).expect("midnight");
    format!(
        "{amount} on {}",
        date(at, DateForm::Medium, locale).as_str()
    )
}

/// The scripted OS: a locale read waits while the gate is closed.
struct Os {
    gate: Mutex<bool>,
    opened: Condvar,
    entered: AtomicU32,
    left: AtomicU32,
}

impl Os {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            gate: Mutex::new(false),
            opened: Condvar::new(),
            entered: AtomicU32::new(0),
            left: AtomicU32::new(0),
        })
    }

    fn close_gate(&self) {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }

    fn open_gate(&self) {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = false;
        self.opened.notify_all();
    }
}

/// [`Os`]'s answers: the capture it names, on the 17th.
struct Fake(Arc<Os>, &'static str);

impl LocaleReads for Fake {
    fn locale(&mut self) -> Locale {
        self.0.entered.fetch_add(1, Ordering::SeqCst);
        let gate = self.0.gate.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.0
                .opened
                .wait_while(gate, |closed| *closed)
                .unwrap_or_else(PoisonError::into_inner),
        );
        let read = captured(self.1);
        self.0.left.fetch_add(1, Ordering::SeqCst);
        read
    }

    fn today(&mut self) -> (CivilDate, ZoneKey) {
        (day(17), BERLIN)
    }

    fn watch_day_end(&mut self, _: &LocaleRoute) {}

    fn zone_moved(&mut self) {}
}

fn spawn(os: &Arc<Os>, id: &'static str) -> LocaleRoute {
    LocaleRoute::spawn(Fake(Arc::clone(os), id)).expect("the reader")
}

/// Poll `holds` until it does; panics after two minutes of counted time.
fn until(what: &str, holds: impl Fn() -> bool) {
    assert!(
        counted::until(Duration::from_mins(2), holds),
        "waited two minutes for {what}"
    );
}

/// What `f` gives, which must take less than a minute of counted time.
fn promptly<R>(what: &str, f: impl FnOnce() -> R) -> R {
    let (result, took) = counted::while_running(f);
    assert!(took.counted < Duration::from_mins(1), "{what}: {took:?}");
    result
}

/// What a window showed: each text its root measured, in order, a repeat
/// left out: the one it formats from the facts, then the one setup kept.
type Shown = Arc<Mutex<Vec<[String; 2]>>>;

fn shown(out: &Shown) -> Vec<[String; 2]> {
    out.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

struct Root {
    kept: StateId<Kept>,
    out: Shown,
}

impl Body for Root {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        let kept = rd.local(&rd.state(self.kept).text).clone();
        let now = [text(rd.locale(), rd.today()), kept];
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        if out.last() != Some(&now) {
            out.push(now);
        }
        Size::new(100.0, 20.0)
    }
}

/// A window opened on `route` as the runner opens one, waiting at most
/// `bound`. Its setup formats a text and keeps it; with `redo`, a locale
/// handler formats it again on a change.
fn open_within(route: &LocaleRoute, bound: Duration, redo: bool) -> (Harness, Shown) {
    let out = Shown::default();
    let into = Arc::clone(&out);
    let harness =
        Harness::with_locale_route(Env::PANEL, route, bound, move |cx: &mut SetupCx<'_>| {
            let first = text(cx.locale(), cx.today());
            let kept = cx.insert_state(|cx| Kept {
                text: cx.local(first),
            });
            if redo {
                cx.on_locale(move |cx: &mut LocaleCx<'_>| {
                    let again = text(cx.locale(), cx.today());
                    cx.update(kept, |s, marks| s.text.set(marks, again));
                });
            }
            Root { kept, out: into }
        });
    (harness, out)
}

fn open(route: &LocaleRoute) -> (Harness, Shown) {
    open_within(route, BOUND, false)
}

/// Opens the gate once the opening window waits on the route: the wait
/// comes first by construction, not by a head start.
fn open_once_waited(os: &Arc<Os>, route: &LocaleRoute) -> std::thread::JoinHandle<()> {
    let (opener, waits) = (Arc::clone(os), route.clone());
    std::thread::spawn(move || {
        until("the opening window's wait", || waits.start_waits() >= 1);
        opener.open_gate();
    })
}

/// Opens the gate after 90 s of counted time whatever happens, so a wait
/// that a change made unbounded fails its test's minute check instead of
/// hanging it.
fn open_late_anyway(os: &Arc<Os>) {
    let opener = Arc::clone(os);
    let _ = std::thread::spawn(move || {
        counted::until(Duration::from_secs(90), || false);
        opener.open_gate();
    });
}

/// A window opened on a German system shows its amounts and dates in German
/// from its first frame, in a node and in the text setup kept, and waits
/// for nothing when the read ended before it opened.
#[test]
fn a_window_opens_in_the_users_formats() {
    let os = Os::new();
    let route = spawn(&os, "de_DE");
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    let (mut harness, out) = open(&route);
    let _ = harness.steps(4);
    assert_eq!(shown(&out), [[GERMAN, GERMAN]]);
    assert_eq!(route.start_waits(), 0, "the window waited on the reader");
    route.close();
}

/// A window that opens while the start read is under way waits for it
/// before setup: neither setup nor any frame shows another format first.
#[test]
fn a_window_opened_during_the_start_read_waits_for_it_before_setup() {
    let os = Os::new();
    let route = spawn(&os, "de_DE");
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the locale read to begin", || {
        os.entered.load(Ordering::SeqCst) == 1
    });
    let opener = open_once_waited(&os, &route);
    let (mut harness, out) = promptly("the window waited out the bound", || open(&route));
    opener.join().expect("the opener");
    let _ = harness.steps(4);
    assert_eq!(shown(&out), [[GERMAN, GERMAN]]);
    assert_eq!(route.start_waits(), 1);
    route.close();
}

/// A locale read that hangs holds the window for the bound and no longer:
/// it opens on the right day in the ASCII formats. When the read comes it
/// is handed over as an event, and one frame shows it everywhere: the node
/// that formats from the facts and the text setup kept, which the app's
/// locale handler formats again.
#[test]
fn a_read_that_hangs_opens_the_window_at_the_bound_and_reaches_it_later() {
    const SHORT: Duration = Duration::from_millis(50);
    let os = Os::new();
    let route = spawn(&os, "de_DE");
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the locale read to begin", || {
        os.entered.load(Ordering::SeqCst) == 1
    });
    let posted = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&posted);
    route.set_post(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let before = posted.load(Ordering::SeqCst);
    open_late_anyway(&os);
    let start = Instant::now();
    let (mut harness, out) = promptly("the wait did not keep its bound", || {
        open_within(&route, SHORT, true)
    });
    let took = start.elapsed();
    assert!(took >= SHORT, "the wait ended before its bound: {took:?}");
    assert_eq!(os.left.load(Ordering::SeqCst), 0, "the read answered");
    let _ = harness.steps(2);
    assert_eq!(shown(&out), [[ASCII, ASCII]]);
    os.open_gate();
    until("the late read's post", || {
        posted.load(Ordering::SeqCst) > before
    });
    // The runner sends the loop the newest value on a post.
    harness.locale(route.newest().expect("the late read"));
    let _ = harness.steps(4);
    assert_eq!(
        shown(&out),
        [[ASCII, ASCII], [GERMAN, GERMAN]],
        "one change, both texts in it"
    );
    assert_eq!(route.start_waits(), 1, "the late read was waited on");
    route.close();
}

/// After it opened the window never waits on the reader: with the reader
/// held inside a read, frames, input and new facts sent as events all go
/// through.
#[test]
fn an_open_window_never_waits_on_the_reader() {
    let os = Os::new();
    let route = spawn(&os, "de_DE");
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    let (mut harness, _) = open(&route);
    // The reader is held inside its next read for the rest of the test.
    os.close_gate();
    route.kick(LocaleKinds::REGION);
    until("the held read", || os.entered.load(Ordering::SeqCst) == 2);
    open_late_anyway(&os);
    let newest = route.newest().expect("the start value");
    promptly("a frame waited on the held reader", || {
        for x in [10.0, 20.0, 30.0, 40.0] {
            harness.pointer_move(x, 10.0);
            let _ = harness.steps(2);
        }
        harness.locale(LocaleFacts::new(
            Arc::clone(&newest.locale),
            day(18),
            newest.zone + 1,
            newest.seq + 1,
        ));
        let _ = harness.steps(4);
    });
    let lease = harness.core_mut().phases_mut().lease();
    assert_eq!((lease.today(), lease.zone()), (day(18), newest.zone + 1));
    assert_eq!(route.start_waits(), 0, "the window waited on the reader");
    os.open_gate();
    route.close();
}

/// With no reader (off macOS, or a thread that did not start) the window
/// opens with no date, says so, and waits for nothing; the first facts
/// bring one.
#[test]
fn a_window_with_no_reader_opens_unread() {
    let mut harness = Harness::with_root(Env::PANEL, Config::default(), |_: &mut SetupCx<'_>| {
        struct Bare;
        impl Body for Bare {}
        Bare
    });
    let lease = harness.core_mut().phases_mut().lease();
    assert_eq!(
        (lease.today(), lease.known_today()),
        (CivilDate::EPOCH, None)
    );
    harness.locale(LocaleFacts::new(Locale::ascii(), day(17), 0, 1));
    let _ = harness.steps(2);
    let lease = harness.core_mut().phases_mut().lease();
    assert_eq!(lease.known_today(), Some(day(17)));
}

/// The calendar test: a Buddhist-calendar system (the th_TH capture) opens
/// a window on the same Gregorian today as a Gregorian one, and the window
/// writes its year in the Gregorian calendar whatever the locale's own
/// calendar is.
#[test]
fn gregorian_and_buddhist_locales_keep_the_gregorian_today() {
    for (id, calendar) in [("de_DE", "gregorian"), ("th_TH", "buddhist")] {
        let raw = kui_locale::testing::fixture(id).raw;
        assert_eq!(raw.calendar, calendar, "{id}'s capture");
        let os = Os::new();
        let route = spawn(&os, id);
        route.kick(LocaleKinds::ALL);
        until("the start read", || route.start_now().1);
        let (mut harness, _) = open(&route);
        let _ = harness.steps(2);
        let lease = harness.core_mut().phases_mut().lease();
        assert!(lease.locale().same_facts(&captured(id)), "{id}: the locale");
        assert_eq!(lease.today(), day(17), "{id}: today");
        let noon = CivilDateTime::new(lease.today(), 12, 0, 0, 0).expect("noon");
        assert_eq!(
            date(noon, DateForm::Year, lease.locale()).as_str(),
            "2026",
            "{id}: the year in the Gregorian calendar"
        );
        route.close();
    }
}
