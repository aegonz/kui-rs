//! The locale route: the reader's passes on scripted OS answers, and the
//! thread's hand-offs. No check reads the clock below a minute: each wait
//! polls a state the code under test sets, with a generous cap in counted
//! time ([`counted`]), which a stop of the test run does not use up.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use kui_frame::counted;
use kui_locale::testing::fixture;
use kui_locale::{CivilDate, Locale};

use super::{LocaleKinds, LocaleReader, LocaleReads, LocaleRoute, StartTake, ZoneKey};

const BERLIN: ZoneKey = ZoneKey { name: 1, rules: 10 };
const TOKYO: ZoneKey = ZoneKey { name: 2, rules: 20 };
/// [`TOKYO`]'s name with other rules: a time zone data update, which moves
/// the zone though its name stays.
const TOKYO_NEW_RULES: ZoneKey = ZoneKey { name: 2, rules: 21 };

fn day(day: u8) -> CivilDate {
    CivilDate::new(2026, 12, day).expect("a date")
}

fn locale(id: &str) -> Locale {
    Locale::from_raw(&fixture(id).raw).0
}

/// What the scripted OS answers, and what the reader did.
struct Os {
    locale: Mutex<&'static str>,
    today: Mutex<(CivilDate, ZoneKey)>,
    /// While `true`, a locale read waits in it.
    gate: Mutex<bool>,
    opened: Condvar,
    /// Locale reads begun, and ended.
    entered: AtomicU32,
    left: AtomicU32,
    log: Mutex<Vec<&'static str>>,
}

impl Os {
    fn new(id: &'static str, today: CivilDate, zone: ZoneKey) -> Arc<Self> {
        Arc::new(Self {
            locale: Mutex::new(id),
            today: Mutex::new((today, zone)),
            gate: Mutex::new(false),
            opened: Condvar::new(),
            entered: AtomicU32::new(0),
            left: AtomicU32::new(0),
            log: Mutex::new(Vec::new()),
        })
    }

    fn set_locale(&self, id: &'static str) {
        *self.locale.lock().unwrap_or_else(PoisonError::into_inner) = id;
    }

    fn set_today(&self, today: CivilDate, zone: ZoneKey) {
        *self.today.lock().unwrap_or_else(PoisonError::into_inner) = (today, zone);
    }

    fn close_gate(&self) {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }

    fn open_gate(&self) {
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = false;
        self.opened.notify_all();
    }

    fn note(&self, what: &'static str) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(what);
    }

    fn log(&self) -> Vec<&'static str> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Fake(Arc<Os>);

impl LocaleReads for Fake {
    fn locale(&mut self) -> Locale {
        // The id as the read starts: a change during it is the next read's.
        let id = *self.0.locale.lock().unwrap_or_else(PoisonError::into_inner);
        self.0.entered.fetch_add(1, Ordering::SeqCst);
        let gate = self.0.gate.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.0
                .opened
                .wait_while(gate, |closed| *closed)
                .unwrap_or_else(PoisonError::into_inner),
        );
        let read = locale(id);
        self.0.left.fetch_add(1, Ordering::SeqCst);
        read
    }

    fn today(&mut self) -> (CivilDate, ZoneKey) {
        *self.0.today.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn watch_day_end(&mut self, _: &LocaleRoute) {}

    fn zone_moved(&mut self) {
        self.0.note("zone moved");
    }
}

/// Poll `holds` until it does; panics after two minutes of counted time.
fn until(what: &str, holds: impl Fn() -> bool) {
    assert!(
        counted::until(Duration::from_mins(2), holds),
        "waited two minutes for {what}"
    );
}

/// The start take, which must end well before its bound of two minutes.
fn take_early(route: &LocaleRoute) -> StartTake {
    let (take, took) = counted::while_running(|| route.wait_start(Duration::from_mins(2)));
    assert!(
        took.counted < Duration::from_mins(1),
        "the take waited out its bound"
    );
    take
}

/// Runs `then` on another thread once a start take waits on `route`: the
/// wait comes first by construction, not by a head start.
fn once_waited(
    route: &LocaleRoute,
    then: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let waits = route.clone();
    std::thread::spawn(move || {
        until("a start take's wait", || waits.start_waits() >= 1);
        then();
    })
}

/// [`Fake`], whose every today read kicks the route as an OS whose zone
/// read posts its own notice would.
struct KicksBack(Fake, Arc<OnceLock<LocaleRoute>>);

impl LocaleReads for KicksBack {
    fn locale(&mut self) -> Locale {
        self.0.locale()
    }

    fn today(&mut self) -> (CivilDate, ZoneKey) {
        if let Some(route) = self.1.get() {
            route.kick(LocaleKinds::ZONE.union(LocaleKinds::DAY));
        }
        self.0.today()
    }

    fn watch_day_end(&mut self, route: &LocaleRoute) {
        self.0.watch_day_end(route);
    }

    fn zone_moved(&mut self) {
        self.0.zone_moved();
    }
}

fn spawn(os: &Arc<Os>) -> LocaleRoute {
    LocaleRoute::spawn(Fake(Arc::clone(os))).expect("the reader thread")
}

#[test]
fn the_first_pass_reads_today_and_the_locale() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let mut reader = LocaleReader::new(Fake(Arc::clone(&os)));
    let facts = reader.pass(LocaleKinds::ALL).expect("a first read moves");
    assert_eq!(facts.seq, 1);
    assert_eq!(facts.today, day(17));
    assert_eq!(facts.zone, 0, "the first zone read moves no zone");
    assert!(facts.locale.same_facts(&locale("de_DE")));
    assert!(os.log().is_empty(), "{:?}", os.log());
}

/// A read equal to the last one hands nothing on.
#[test]
fn an_equal_read_hands_nothing_on() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let mut reader = LocaleReader::new(Fake(Arc::clone(&os)));
    let _ = reader.pass(LocaleKinds::ALL);
    for kinds in [
        LocaleKinds::ALL,
        LocaleKinds::REGION,
        LocaleKinds::ZONE,
        LocaleKinds::DAY,
    ] {
        assert_eq!(reader.pass(kinds), None, "{kinds:?}");
    }
    // A fresh value with the same facts is no change either.
    os.set_locale("de_DE");
    assert_eq!(reader.pass(LocaleKinds::REGION), None);
}

/// A read whose locale did not change carries the same `Arc`, so a
/// window that compares by identity re-runs no reader of the locale.
#[test]
fn an_unchanged_locale_keeps_its_arc() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let mut reader = LocaleReader::new(Fake(Arc::clone(&os)));
    let first = reader.pass(LocaleKinds::ALL).expect("a first read");
    os.set_today(day(18), BERLIN);
    let next = reader.pass(LocaleKinds::ALL).expect("the day moved");
    assert_eq!((next.seq, next.today), (2, day(18)));
    assert!(Arc::ptr_eq(&first.locale, &next.locale));
    os.set_locale("en_US");
    let region = reader.pass(LocaleKinds::REGION).expect("the region moved");
    assert!(region.locale.same_facts(&locale("en_US")));
    assert!(!Arc::ptr_eq(&first.locale, &region.locale));
}

/// An unchanged zone (its name and rules) moves nothing; a moved one
/// counts one more and calls the clock's hook, whichever kind read it.
#[test]
fn only_a_moved_zone_counts() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let mut reader = LocaleReader::new(Fake(Arc::clone(&os)));
    let _ = reader.pass(LocaleKinds::ALL);
    assert_eq!(reader.pass(LocaleKinds::ZONE), None);
    assert!(os.log().is_empty(), "{:?}", os.log());
    os.set_today(day(17), TOKYO);
    let moved = reader.pass(LocaleKinds::DAY).expect("the zone moved");
    assert_eq!((moved.zone, moved.today), (1, day(17)));
    assert_eq!(os.log(), ["zone moved"]);
    assert_eq!(reader.pass(LocaleKinds::ZONE), None);
    os.set_today(day(17), TOKYO_NEW_RULES);
    let updated = reader.pass(LocaleKinds::ZONE).expect("the rules moved");
    assert_eq!(
        updated.zone, 2,
        "new rules under the same name move the zone"
    );
    assert_eq!(os.log(), ["zone moved", "zone moved"]);
}

/// A kick during a read is read after it, kinds and all: the region read
/// under way returns the old locale, and the zone and the new locale kicked
/// meanwhile are both read next.
#[test]
fn kicks_during_a_read_are_all_read_after_it() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the start read to begin", || {
        os.entered.load(Ordering::SeqCst) == 1
    });
    os.set_locale("en_US");
    route.kick(LocaleKinds::REGION);
    os.set_today(day(17), TOKYO);
    route.kick(LocaleKinds::ZONE);
    os.open_gate();
    until("the second locale read to end", || {
        os.left.load(Ordering::SeqCst) == 2
    });
    until("the new locale to be handed on", || {
        route
            .newest()
            .is_some_and(|facts| facts.locale.same_facts(&locale("en_US")))
    });
    let newest = route.newest().expect("a value");
    assert_eq!(newest.zone, 1, "{newest:?}");
    route.close();
}

/// The clock's zone is read again before the value that carries the move
/// is posted: a clock painted for it already has the new zone.
#[test]
fn the_clock_hook_runs_before_the_post() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    let on_post = Arc::clone(&os);
    route.set_post(move || on_post.note("post"));
    let before = os.log().len();
    os.set_today(day(17), TOKYO);
    route.kick(LocaleKinds::ZONE);
    until("the zone's value", || {
        route.newest().is_some_and(|facts| facts.zone == 1)
    });
    until("its post", || os.log().len() >= before + 2);
    assert_eq!(os.log()[before..], ["zone moved", "post"]);
    route.close();
}

/// A value found before the runner's loop exists is posted when
/// the loop sets its post.
#[test]
fn a_value_found_before_the_post_is_set_is_posted_then() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    let posted = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&posted);
    route.set_post(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(posted.load(Ordering::SeqCst), 1);
    route.close();
}

/// An equal read posts nothing: after the start read, a kick that finds
/// the same facts hands nothing on. A day change kicked after it is the
/// barrier: its value is numbered right after the start read's.
#[test]
fn an_equal_read_posts_nothing() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    let (start, posts) = (route.newest().expect("the start value"), route.posts());
    route.kick(LocaleKinds::ALL);
    until("the equal read to end", || {
        os.left.load(Ordering::SeqCst) == 2
    });
    os.set_today(day(18), BERLIN);
    route.kick(LocaleKinds::DAY);
    until("the day's value", || {
        route.newest().is_some_and(|facts| facts.today == day(18))
    });
    let newest = route.newest().expect("a value");
    assert_eq!(newest.seq, start.seq + 1, "{newest:?}");
    assert_eq!(route.posts(), posts + 1);
    route.close();
}

/// After the close nothing is handed on: a read under way ends unread, and
/// the thread ends (it held the route's last other reference).
#[test]
fn after_the_close_nothing_is_handed_on() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    let on_post = Arc::clone(&os);
    route.set_post(move || on_post.note("post"));
    let (newest, posts, log) = (route.newest(), route.posts(), os.log());
    os.close_gate();
    os.set_locale("en_US");
    route.kick(LocaleKinds::REGION);
    until("the region read to begin", || {
        os.entered.load(Ordering::SeqCst) == 2
    });
    route.close();
    os.open_gate();
    until("the reader thread to end", || {
        Arc::strong_count(&route.shared) == 1
    });
    assert_eq!(route.newest(), newest);
    assert_eq!(route.posts(), posts);
    assert_eq!(os.log(), log);
}

/// The start take returns as the start read's locale is handed on, not at
/// its bound.
#[test]
fn the_start_read_frees_the_start_take() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the start read to begin", || {
        os.entered.load(Ordering::SeqCst) == 1
    });
    let opener = Arc::clone(&os);
    let open = once_waited(&route, move || opener.open_gate());
    let take = take_early(&route);
    assert!(take.ended && !take.waited.is_zero(), "{take:?}");
    let facts = take.facts.expect("the start value");
    assert!(facts.locale.same_facts(&locale("de_DE")));
    assert_eq!(route.start_waits(), 1);
    open.join().expect("the opener");
    // The read has ended: another take has it with no wait.
    let again = route.wait_start(Duration::from_mins(2));
    assert_eq!((again.ended, again.waited), (true, Duration::ZERO));
    assert_eq!(route.start_waits(), 1);
    route.close();
}

/// A take whose bound passes first says so, and holds what was read by
/// then: today, with the ASCII locale.
#[test]
fn a_take_past_its_bound_holds_what_was_read() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the start read to begin", || {
        os.entered.load(Ordering::SeqCst) == 1
    });
    let bound = Duration::from_millis(20);
    let take = route.wait_start(bound);
    assert!(!take.ended && take.waited >= bound, "{take:?}");
    let facts = take.facts.expect("today was read first");
    assert_eq!(facts.today, day(17));
    assert!(facts.locale.same_facts(&Locale::ascii()));
    os.open_gate();
    route.close();
}

/// The close frees a start take that waits.
#[test]
fn the_close_frees_the_start_take() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let route = spawn(&os);
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the start read to begin", || {
        os.entered.load(Ordering::SeqCst) == 1
    });
    let closer = route.clone();
    let close = once_waited(&route, move || closer.close());
    let take = take_early(&route);
    assert!(!take.ended, "{take:?}");
    close.join().expect("the closer");
    os.open_gate();
}

/// A kick the reader's own read raises is dropped: with the reader held
/// in a region read that followed a today read, nothing is left kicked, so
/// the reader parks after it instead of reading again for ever.
#[test]
fn a_kick_from_the_readers_own_read_is_dropped() {
    let os = Os::new("de_DE", day(17), BERLIN);
    let cell = Arc::new(OnceLock::new());
    let route = LocaleRoute::spawn(KicksBack(Fake(Arc::clone(&os)), Arc::clone(&cell)))
        .expect("the reader thread");
    assert!(cell.set(route.clone()).is_ok());
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    os.close_gate();
    route.kick(LocaleKinds::ALL);
    until("the held region read", || {
        os.entered.load(Ordering::SeqCst) == 2
    });
    assert_eq!(
        route.shared.mask.load(Ordering::Acquire),
        0,
        "the reader's own today read kicked it again"
    );
    assert_eq!(route.passes(), 2, "one pass each kick");
    os.open_gate();
    route.close();
}

/// A read that panics ends the reader and frees a take that waits on it:
/// the window opens at once, not after the bound.
#[test]
fn a_reader_that_panics_frees_the_start_take() {
    struct Panics;
    impl LocaleReads for Panics {
        fn locale(&mut self) -> Locale {
            panic!("a locale read that fails (this test's own)");
        }

        fn today(&mut self) -> (CivilDate, ZoneKey) {
            (day(17), BERLIN)
        }

        fn watch_day_end(&mut self, _: &LocaleRoute) {}

        fn zone_moved(&mut self) {}
    }
    let route = LocaleRoute::spawn(Panics).expect("the reader thread");
    route.kick(LocaleKinds::ALL);
    let take = take_early(&route);
    assert!(!take.ended, "{take:?}");
    assert_eq!(take.facts.map(|facts| facts.today), Some(day(17)));
}

/// A wall clock the test sets, in hours since the 17th began, and the one
/// alarm the reader keeps on it, as `WallTimer` does: it goes off once, on
/// another thread than the reader's, when the clock reads its hour or later,
/// however the clock got there, and at once when it is set for an hour
/// already past.
#[derive(Default)]
struct Clock {
    hour: AtomicU32,
    /// The hour it moves to right after the next read of today; 0 for none.
    moves_to: AtomicU32,
    alarm: Mutex<Option<(u32, LocaleRoute)>>,
}

impl Clock {
    fn set(&self, hour: u32) {
        self.hour.store(hour, Ordering::SeqCst);
        let mut alarm = self.alarm.lock().unwrap_or_else(PoisonError::into_inner);
        if alarm.as_ref().is_some_and(|(at, _)| hour >= *at) {
            let (_, route) = alarm.take().expect("an alarm");
            route.kick(LocaleKinds::DAY);
        }
    }

    /// Sets the alarm for `hour`.
    fn arm(self: &Arc<Self>, hour: u32, route: LocaleRoute) {
        *self.alarm.lock().unwrap_or_else(PoisonError::into_inner) = Some((hour, route));
        let now = self.hour.load(Ordering::SeqCst);
        if now >= hour {
            let clock = Arc::clone(self);
            let _ = std::thread::spawn(move || clock.set(now));
        }
    }

    fn alarm(&self) -> Option<u32> {
        let alarm = self.alarm.lock().unwrap_or_else(PoisonError::into_inner);
        alarm.as_ref().map(|&(at, _)| at)
    }
}

/// [`Fake`], whose today is [`Clock`]'s; and the hour that day ends, kept
/// from the read as the trait asks.
struct OnClock(Fake, Arc<Clock>, u32);

impl LocaleReads for OnClock {
    fn locale(&mut self) -> Locale {
        self.0.locale()
    }

    fn today(&mut self) -> (CivilDate, ZoneKey) {
        let days = self.1.hour.load(Ordering::SeqCst) / 24;
        self.2 = (days + 1) * 24;
        let moves_to = self.1.moves_to.swap(0, Ordering::SeqCst);
        if moves_to != 0 {
            self.1.hour.store(moves_to, Ordering::SeqCst);
        }
        (
            day(17 + u8::try_from(days).expect("a December day")),
            BERLIN,
        )
    }

    fn watch_day_end(&mut self, route: &LocaleRoute) {
        self.1.arm(self.2, route.clone());
    }

    fn zone_moved(&mut self) {}
}

/// A route on [`Clock`] at 23:00 on the 17th, its start read ended and its
/// alarm set for that midnight.
fn on_clock() -> (Arc<Os>, Arc<Clock>, LocaleRoute) {
    let os = Os::new("de_DE", day(17), BERLIN);
    let clock = Arc::new(Clock::default());
    clock.set(23);
    let route = LocaleRoute::spawn(OnClock(Fake(Arc::clone(&os)), Arc::clone(&clock), 0))
        .expect("the reader thread");
    route.kick(LocaleKinds::ALL);
    until("the start read", || route.start_now().1);
    assert_eq!(clock.alarm(), Some(24), "midnight");
    (os, clock, route)
}

/// The new day and the next midnight's alarm, waited for.
fn until_day(route: &LocaleRoute, clock: &Clock, today: CivilDate, alarm: u32) {
    until("the day and its alarm", || {
        clock.alarm() == Some(alarm) && route.newest().is_some_and(|facts| facts.today == today)
    });
}

/// The day rolls at midnight with no kick of the app's: one read of today,
/// one value, the locale not read again, and the alarm set for the next
/// midnight.
#[test]
fn the_day_rolls_at_midnight() {
    let (os, clock, route) = on_clock();
    let start = route.newest().expect("the start value");
    clock.set(24);
    until_day(&route, &clock, day(18), 48);
    let newest = route.newest().expect("the new day");
    assert_eq!(newest.seq, start.seq + 1, "one value: {newest:?}");
    assert!(Arc::ptr_eq(&newest.locale, &start.locale));
    assert_eq!(os.entered.load(Ordering::SeqCst), 1, "one locale read");
    assert_eq!(route.passes(), 2, "the start read and one midnight");
    route.close();
}

/// A midnight that passes right after today was read, before the alarm for
/// it is set, is not lost: the alarm is for that midnight, so it goes off
/// at once and the new day is read.
#[test]
fn a_midnight_during_the_read_rolls_the_day() {
    let (_os, clock, route) = on_clock();
    clock.moves_to.store(24, Ordering::SeqCst);
    route.kick(LocaleKinds::DAY);
    until_day(&route, &clock, day(18), 48);
    assert_eq!(route.passes(), 3, "the start, the 17th again and the 18th");
    route.close();
}

/// A machine that slept from 23:00 to 08:00 shows the new day as it wakes:
/// the alarm is on the wall clock, which passed it.
#[test]
fn a_midnight_slept_through_shows_the_new_day() {
    let (_os, clock, route) = on_clock();
    clock.set(24 + 8);
    until_day(&route, &clock, day(18), 48);
    // Two midnights in one sleep are one read.
    clock.set(3 * 24 + 9);
    until_day(&route, &clock, day(20), 4 * 24);
    assert_eq!(route.passes(), 3);
    route.close();
}

/// A clock set back reaches no midnight, so the OS's notice of the set
/// kicks the reader: it shows the earlier day again and moves its alarm to
/// that day's end, where the day rolls once more.
#[test]
fn a_clock_set_back_shows_the_earlier_day_and_rolls_again() {
    let (_os, clock, route) = on_clock();
    clock.set(25);
    until_day(&route, &clock, day(18), 48);
    clock.set(22);
    route.kick(LocaleKinds::DAY);
    until_day(&route, &clock, day(17), 24);
    clock.set(24);
    until_day(&route, &clock, day(18), 48);
    route.close();
}
