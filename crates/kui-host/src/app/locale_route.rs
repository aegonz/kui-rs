//! The live locale route's host half: one reader thread reads the user's
//! locale facts, at the start and again when it is told that they may have
//! changed, and hands a changed value on.
//!
//! A kick names what may have moved ([`LocaleKinds`]). It ORs its kinds
//! into one atomic mask and unparks the thread, and the thread swaps the
//! mask out and reads the union: a kick during a read is read after it,
//! and many kicks during one read cost one more read, not one each. A kick
//! made on the reader thread itself (a notice the read's own OS calls
//! post, delivered inline) is dropped: the read under way already sees
//! what it would report, and taking it would read again for ever.
//! Today and the time zone are read before the locale, the short read
//! before the ~15 ms one, so the first value already carries the right
//! date.
//! Each pass compares with what it read last and hands on only a change
//! ([`LocaleReader::pass`]), numbered: the newest value goes into a slot,
//! whose lock is held for the swap only, never across a read, and the
//! runner is told through `post`, which it sets once its event loop's
//! proxy exists ([`LocaleRoute::set_post`]). A value found before that
//! waits in the slot, and `set_post` tells at once.
//!
//! **The day.** After each read of today the reader asks to be kicked when
//! that day ends ([`LocaleReads::watch_day_end`], a timer on the wall
//! clock), and parks with no timeout: an idle app wakes once a day, at
//! midnight, and a machine that slept through midnight shows the new day as
//! it wakes. A clock set by hand kicks it too, as one set back moves
//! today without reaching a midnight.
//!
//! No thread waits on the reader but the one that opens a window, once and
//! bounded, before the app's setup ([`LocaleRoute::wait_start`]): every
//! later value reaches a window as an event the runner sends after a
//! `post`, and a read equal to the last one posts nothing. The thread is
//! never joined: after [`LocaleRoute::close`] it hands on nothing it reads
//! and ends at its next turn. Dropping every clone of the route without
//! `close` does not end it: the thread stays for the rest of the process.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use kui_locale::{CivilDate, Locale, LocaleFacts};

/// What may have moved: a set of [`Self::REGION`], [`Self::ZONE`] and
/// [`Self::DAY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LocaleKinds(u8);

impl LocaleKinds {
    /// Nothing.
    pub const NONE: Self = Self(0);
    /// The region's formats: read the locale again.
    pub const REGION: Self = Self(1);
    /// The system time zone: read it and today again.
    pub const ZONE: Self = Self(2);
    /// The date (a midnight, a clock set by hand): read today again.
    pub const DAY: Self = Self(4);
    /// Every kind: the start read.
    pub const ALL: Self = Self(7);

    /// The kinds of both.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether any kind of `other` is in `self`.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether it holds no kind.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

/// The system time zone as a read saw it.
///
/// Its name's hash and its rules' hash. A read whose key equals the last
/// one's moved no zone: a daylight-saving change moves neither half, while
/// another zone, or new rules under the same name (a time zone data
/// update), moves one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZoneKey {
    /// A hash of the zone's name (`Europe/Berlin`).
    pub name: u64,
    /// A hash of the zone's rules: its time zone data as the OS holds it,
    /// or, when the OS gives none, of its offset from UTC at the read
    /// (never the name alone).
    pub rules: u64,
}

/// What a pass reads from the OS. Each call blocks the reader thread only.
pub trait LocaleReads: Send + 'static {
    /// The user's locale, derived and checked (`read_locale(None)`).
    fn locale(&mut self) -> Locale;

    /// Today in the system time zone, and that zone, read afresh (the
    /// OS's cached zone reset first).
    fn today(&mut self) -> (CivilDate, ZoneKey);

    /// Have `route` kicked with [`LocaleKinds::DAY`], from another thread,
    /// once the wall clock reaches the end of the day that [`Self::today`]
    /// last read, in place of what an earlier call asked for. The end is
    /// that read's own: a midnight that passed since then kicks at once.
    /// Called after each [`Self::today`].
    fn watch_day_end(&mut self, route: &LocaleRoute);

    /// The system zone moved: the clock's own zone is read again here
    /// (kui-time's `refresh_local`), on the reader thread, before the
    /// value that carries the move is handed on.
    fn zone_moved(&mut self);
}

/// The reader's own state: what it read last, and its count of values.
pub struct LocaleReader<R> {
    reads: R,
    locale: Arc<Locale>,
    today: CivilDate,
    zone_key: Option<ZoneKey>,
    zone: u32,
    seq: u64,
}

impl<R: LocaleReads> LocaleReader<R> {
    /// A reader that has read nothing: what a window is born with, the
    /// ASCII locale, today unread and the zone's count at 0.
    #[must_use]
    pub fn new(reads: R) -> Self {
        Self {
            reads,
            locale: Locale::ascii(),
            today: CivilDate::EPOCH,
            zone_key: None,
            zone: 0,
            seq: 0,
        }
    }

    /// Read what `kinds` name, today and the zone before the locale; the
    /// whole facts, numbered after the last, when any moved, else `None`.
    /// A locale whose facts did not change keeps its `Arc`, so a window
    /// that compares by identity re-runs nothing for it. A moved zone
    /// counts one more and calls [`LocaleReads::zone_moved`] before this
    /// returns. The first zone read moves no zone.
    pub fn pass(&mut self, kinds: LocaleKinds) -> Option<LocaleFacts> {
        let mut moved = false;
        if kinds.intersects(LocaleKinds::ZONE.union(LocaleKinds::DAY)) {
            let (today, key) = self.reads.today();
            let read_before = self.zone_key.is_some();
            if self.zone_key.replace(key).is_some_and(|last| last != key) {
                self.zone = self.zone.wrapping_add(1);
                self.reads.zone_moved();
                moved = true;
            }
            if today != self.today {
                if read_before {
                    // Beside the day timer's own line (`locale_os`), what a
                    // log of an app left open overnight shows of midnight.
                    tracing::info!(from = ?self.today, to = ?today, "today changed");
                }
                self.today = today;
                moved = true;
            }
        }
        if kinds.intersects(LocaleKinds::REGION) {
            let locale = self.reads.locale();
            if !self.locale.same_facts(&locale) {
                self.locale = Arc::new(locale);
                moved = true;
            }
        }
        if !moved {
            return None;
        }
        self.seq += 1;
        Some(LocaleFacts::new(
            Arc::clone(&self.locale),
            self.today,
            self.zone,
            self.seq,
        ))
    }
}

/// The reader thread and what it hands on (module doc). Cloning it shares
/// the one reader.
#[derive(Clone)]
pub struct LocaleRoute {
    shared: Arc<Shared>,
}

thread_local! {
    /// Set on a route's reader thread, for its life: a kick made there is
    /// one its own read raised ([`LocaleRoute::kick`]).
    static ON_READER: Cell<bool> = const { Cell::new(false) };
}

struct Shared {
    /// The kinds kicked and not yet read.
    mask: AtomicU8,
    /// Set by [`LocaleRoute::close`]: nothing more is handed on.
    closing: AtomicBool,
    slot: Mutex<Slot>,
    /// Signalled when the start read ends, or can no longer.
    ended: Condvar,
    post: OnceLock<Box<dyn Fn() + Send + Sync>>,
    thread: OnceLock<Thread>,
    /// How many start takes had to wait ([`LocaleRoute::wait_start`]).
    start_waits: AtomicU32,
    /// How many times a value was handed on (`post` called, or kept for
    /// it).
    posts: AtomicU32,
    /// How many turns read something.
    passes: AtomicU32,
}

#[derive(Default)]
struct Slot {
    newest: Option<LocaleFacts>,
    /// The first locale read (the start read's) has ended.
    started: bool,
    /// The reader thread has ended: no read comes any more.
    gone: bool,
}

/// What a window opens with ([`LocaleRoute::wait_start`]).
#[derive(Debug, Clone, PartialEq)]
pub struct StartTake {
    /// The newest facts handed on. Without the start read's locale (see
    /// [`Self::ended`]) they hold the ASCII locale and, once read, today.
    pub facts: Option<LocaleFacts>,
    /// Whether the start read's locale is in them. `false` when the bound
    /// passed first, the reader ended, or the run is closing.
    pub ended: bool,
    /// How long the take waited: zero when the read had ended before it.
    pub waited: Duration,
}

/// Marks the reader thread's end, a panic's too, so a take that waits on
/// it is freed at once.
struct Gone<'a>(&'a Shared);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        self.0.slot().gone = true;
        self.0.ended.notify_all();
    }
}

impl Shared {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep `facts` as the newest and tell the runner, unless the close
    /// began.
    fn hand_on(&self, facts: LocaleFacts) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        // Counted before the value shows, so whoever sees the value sees
        // its count; the old value drops after the lock.
        self.posts.fetch_add(1, Ordering::Relaxed);
        let old = self.slot().newest.replace(facts);
        drop(old);
        if let Some(post) = self.post.get() {
            post();
        }
    }

    fn region_read(&self) {
        let mut slot = self.slot();
        if !slot.started {
            slot.started = true;
            drop(slot);
            self.ended.notify_all();
        }
    }

    fn run(self: &Arc<Self>, mut reader: LocaleReader<impl LocaleReads>) {
        ON_READER.set(true);
        let _gone = Gone(self);
        let route = LocaleRoute {
            shared: Arc::clone(self),
        };
        loop {
            let kinds = LocaleKinds(self.mask.swap(0, Ordering::AcqRel));
            if self.closing.load(Ordering::Acquire) {
                return;
            }
            if kinds.is_empty() {
                thread::park();
                continue;
            }
            self.passes.fetch_add(1, Ordering::Relaxed);
            let quick = kinds.without(LocaleKinds::REGION);
            if !quick.is_empty() {
                let facts = reader.pass(quick);
                reader.reads.watch_day_end(&route);
                if let Some(facts) = facts {
                    self.hand_on(facts);
                }
            }
            if kinds.intersects(LocaleKinds::REGION) {
                if let Some(facts) = reader.pass(LocaleKinds::REGION) {
                    self.hand_on(facts);
                }
                self.region_read();
            }
        }
    }
}

impl LocaleRoute {
    /// Start the reader thread (`kui-locale-read`), idle until a kick: the
    /// runner kicks [`LocaleKinds::ALL`] for the start read. `None` when no
    /// thread can
    /// start: the run keeps the facts a window is born with. A read that
    /// panics ends the thread: the route then keeps the last value it
    /// handed on, and later kicks read nothing.
    #[must_use]
    pub fn spawn(reads: impl LocaleReads) -> Option<Self> {
        let shared = Arc::new(Shared {
            mask: AtomicU8::new(0),
            closing: AtomicBool::new(false),
            slot: Mutex::new(Slot::default()),
            ended: Condvar::new(),
            post: OnceLock::new(),
            thread: OnceLock::new(),
            start_waits: AtomicU32::new(0),
            posts: AtomicU32::new(0),
            passes: AtomicU32::new(0),
        });
        let reader = LocaleReader::new(reads);
        let on_thread = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("kui-locale-read".to_owned())
            .spawn(move || on_thread.run(reader));
        match spawned {
            Ok(handle) => {
                let _ = shared.thread.set(handle.thread().clone());
                Some(Self { shared })
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the locale reader did not start: the run keeps the ASCII locale and no date"
                );
                None
            }
        }
    }

    /// `kinds` may have moved: read them again (module doc).
    /// Never blocks; callable on any thread. On the reader thread itself it
    /// does nothing: the notice came from the read under way. That holds
    /// for any kinds and for every route: a notice of another kind
    /// delivered inline on a reader thread, or a kick of another route from
    /// one, is dropped too (no OS call the reader makes posts one).
    pub fn kick(&self, kinds: LocaleKinds) {
        if ON_READER.get() {
            return;
        }
        self.shared.mask.fetch_or(kinds.0, Ordering::AcqRel);
        if let Some(thread) = self.shared.thread.get() {
            thread.unpark();
        }
    }

    /// Tell the runner of each value handed on from now with `post` (it
    /// sends its loop a notice). A value already waiting is told at once.
    /// Set once: a second call is ignored.
    pub fn set_post(&self, post: impl Fn() + Send + Sync + 'static) {
        if self.shared.post.set(Box::new(post)).is_err() {
            return;
        }
        if self.newest().is_some()
            && let Some(post) = self.shared.post.get()
        {
            post();
        }
    }

    /// The newest value handed on, if any. Never waits on a read.
    #[must_use]
    pub fn newest(&self) -> Option<LocaleFacts> {
        self.shared.slot().newest.clone()
    }

    /// The newest value, and whether the start read's locale is in it
    /// (the first locale read ended). Never waits on a read.
    #[must_use]
    pub fn start_now(&self) -> (Option<LocaleFacts>, bool) {
        let slot = self.shared.slot();
        (slot.newest.clone(), slot.started)
    }

    /// Wait at most `bound` for the start read's locale, then take the
    /// newest value: what a window opens with, before the app's setup runs,
    /// so setup and the first frame both write the user's formats. It
    /// returns at once when the read ended, the reader did, or the close
    /// began. A take whose bound passed first opens the window on what was
    /// read so far; the locale then arrives as any later value does.
    #[must_use]
    pub fn wait_start(&self, bound: Duration) -> StartTake {
        let start = Instant::now();
        let held = |slot: &mut Slot| {
            !slot.started && !slot.gone && !self.shared.closing.load(Ordering::Acquire)
        };
        let mut slot = self.shared.slot();
        let waited = if held(&mut slot) {
            self.shared.start_waits.fetch_add(1, Ordering::Relaxed);
            (slot, _) = (self.shared.ended)
                .wait_timeout_while(slot, bound, held)
                .unwrap_or_else(PoisonError::into_inner);
            start.elapsed()
        } else {
            Duration::ZERO
        };
        StartTake {
            facts: slot.newest.clone(),
            ended: slot.started,
            waited,
        }
    }

    /// The run is ending: nothing read after the close is handed on, and a
    /// start take that waits is freed. A read already being handed on
    /// still stores its value and posts, to a loop that has ended; the
    /// thread ends at its next turn and is not joined.
    pub fn close(&self) {
        self.shared.closing.store(true, Ordering::Release);
        // Through the slot's lock: a take between its check of `closing`
        // and its wait holds the lock, so the notice cannot fall between.
        drop(self.shared.slot());
        self.shared.ended.notify_all();
        if let Some(thread) = self.shared.thread.get() {
            thread.unpark();
        }
    }

    /// How many start takes waited on this route ([`Self::wait_start`]):
    /// none when the read had ended, and never one after a window opened.
    #[must_use]
    pub fn start_waits(&self) -> u32 {
        self.shared.start_waits.load(Ordering::Relaxed)
    }

    /// How many values were handed on: a read equal to the last one hands
    /// none on.
    #[must_use]
    pub fn posts(&self) -> u32 {
        self.shared.posts.load(Ordering::Relaxed)
    }

    /// How many turns of the reader read something: one per batch of
    /// kicks, none while it is idle.
    #[must_use]
    pub fn passes(&self) -> u32 {
        self.shared.passes.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, not(loom)))]
#[path = "locale_route_tests.rs"]
mod tests;
