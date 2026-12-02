//! The wakes a window's UI thread holds back until its frame is out of the
//! way (F-497).
//!
//! A send from the UI thread that finds its consumer task parked has to wake
//! that task. A tokio wake from a thread outside the runtime takes the
//! runtime's injection lock, and when every worker sleeps it makes an unpark
//! system call: p99 3.5 to 5.3 µs and p99.99 up to 14 µs on a quiet machine
//! (window `k1-wake/w-1`). A reducer makes that send inside the frame's
//! build. So while the host's loop has a [`Scope`] open, [`wake`] holds the
//! waker on this thread instead of waking it. The loop wakes what it holds
//! off the frame:
//! - inside the paced present's hold, once the frame is ready for its present
//!   call and enough of the hold is left ([`flush_if`]);
//! - when the scope ends, at the end of the loop's iteration, which is after
//!   the frame's present call or before the loop parks.
//!
//! Outside a scope, [`wake`] wakes at once. That covers a runtime's workers,
//! a thread with no loop, a harness edit, and the loop's own teardown. Every
//! scope wakes what it holds when it ends (on an unwind too), so a held
//! waker always has a wake coming. The wake is the same tokio wake, made on
//! the same thread: deferring changes when it happens, not whether.
//!
//! Only the host's loop and kui-tokio use this module. An app has nothing to
//! call here.
//!
//! Cost: the hold is one thread-local access and one slot write, with no
//! atomic, lock or clock read. A loop with nothing that defers opens no scope
//! ([`enabled`], one relaxed load), and an iteration that runs no app code
//! (an idle tick) opens none either.
//!
//! **Where each held wake went (`metrics`, F-584).** With this crate's
//! `metrics` feature (kui-host's `metrics` turns it on), every drain adds the
//! wakers it wakes to one count per way out ([`Exit`], `exits`): in the
//! hold, right after the present call, or at the scope's end, under the end
//! the loop named for its iteration (`Scope::end_as`). So on any thread
//! `counts().deferred == exits().total() + counts().held`. Without the
//! feature no counting code is compiled: the hold, the drains and the scope
//! are the code above, token for token, and [`Exit`] is a bare enum nothing
//! in such a build uses. With it, each drain first adds the number it is
//! about to wake to one `Cell`: a load, an add and a store, an empty drain's
//! too, with no atomic, lock, clock read or branch.

use std::cell::Cell;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::Waker;

use crate::FramePath;

/// The wakers one thread holds at once. A wake past them is made at once
/// and counted ([`Counts::overflowed`]).
pub const CAPACITY: usize = 32;

/// Something on this process defers: kui-tokio made an outbox.
const USED: u8 = 1;
/// The deferral is switched off ([`set_off`]).
const OFF: u8 = 1 << 1;

/// [`USED`] and [`OFF`]. Relaxed: a loop that reads a stale value opens no
/// scope, and its wakes are made at once, which is always correct.
static STATE: AtomicU8 = AtomicU8::new(0);

/// One thread's held wakers and its counts.
///
/// Every field is a `Cell` and the slots are in `ManuallyDrop`, so the
/// thread-local needs no destructor. The slots are empty whenever no scope is
/// open, because each scope wakes what it holds when it ends, so a thread that
/// exits leaks nothing.
struct Held {
    /// A scope is open on this thread.
    active: Cell<bool>,
    /// A drain is running: a scope opened now owns nothing.
    draining: Cell<bool>,
    /// The held wakers: `slots[..len]`.
    len: Cell<usize>,
    slots: ManuallyDrop<[Cell<Option<Waker>>; CAPACITY]>,
    deferred: Cell<u64>,
    overflowed: Cell<u64>,
    direct_on_ui: Cell<u64>,
    flushed_in_hold: Cell<u64>,
    scopes: Cell<u64>,
    /// Wakers woken, by the way they went out ([`Exit`], `metrics`).
    #[cfg(feature = "metrics")]
    woken: [Cell<u64>; Exit::ALL.len()],
}

impl Held {
    const fn new() -> Self {
        Self {
            active: Cell::new(false),
            draining: Cell::new(false),
            len: Cell::new(0),
            slots: ManuallyDrop::new([const { Cell::new(None) }; CAPACITY]),
            deferred: Cell::new(0),
            overflowed: Cell::new(0),
            direct_on_ui: Cell::new(0),
            flushed_in_hold: Cell::new(0),
            scopes: Cell::new(0),
            #[cfg(feature = "metrics")]
            woken: [const { Cell::new(0) }; Exit::ALL.len()],
        }
    }

    /// Count every waker held now as woken at `exit` (`metrics`): the drain
    /// that follows wakes each of them once, its unwind included ([`Rest`]).
    /// Called just before each drain, so the counts add up to `deferred`
    /// less what is held.
    #[cfg(feature = "metrics")]
    fn count(&self, exit: Exit) {
        let woken = &self.woken[exit as usize];
        woken.set(woken.get() + self.len.get() as u64);
    }

    /// Hold `waker` when a scope is open and a slot is free. Otherwise hand it
    /// back, to be woken at once. Inlined into [`wake`], which is inlined at
    /// every call.
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn hold(&self, waker: Waker) -> Option<Waker> {
        if self.active.get() {
            let len = self.len.get();
            if let Some(slot) = self.slots.get(len) {
                slot.set(Some(waker));
                self.len.set(len + 1);
                self.deferred.set(self.deferred.get() + 1);
                return None;
            }
            self.overflowed.set(self.overflowed.get() + 1);
        } else if FramePath::current() == Some(FramePath::Ui) {
            self.direct_on_ui.set(self.direct_on_ui.get() + 1);
        }
        Some(waker)
    }

    /// Wake every held waker, oldest first. While the drain runs the thread
    /// holds nothing, so a wake that calls [`wake`] again wakes at once, and a
    /// scope it opens owns nothing: neither can land in a slot the drain has
    /// not reached. Afterwards the scope state is as it was before. Returns
    /// whether any waker was woken.
    fn drain(&self) -> bool {
        let len = self.len.replace(0);
        if len == 0 {
            return false;
        }
        let was = self.active.replace(false);
        self.draining.set(true);
        let mut rest = Rest {
            held: self,
            next: 0,
            len,
            was,
        };
        while rest.next < rest.len {
            let waker = self.slots[rest.next].take();
            rest.next += 1;
            if let Some(waker) = waker {
                waker.wake();
            }
        }
        true
    }
}

/// A drain in progress. Its drop restores the scope state, and when a
/// `wake()` unwinds (test builds only; release builds abort) it wakes the
/// slots the drain had not reached, so none is left held.
struct Rest<'a> {
    held: &'a Held,
    next: usize,
    len: usize,
    was: bool,
}

impl Drop for Rest<'_> {
    fn drop(&mut self) {
        while self.next < self.len {
            let waker = self.held.slots[self.next].take();
            self.next += 1;
            if let Some(waker) = waker {
                waker.wake();
            }
        }
        self.held.draining.set(false);
        self.held.active.set(self.was);
    }
}

thread_local! {
    static HELD: Held = const { Held::new() };
}

/// Wake `waker`, or hold it until the open scope wakes it.
///
/// Inlined at every call, with its hold, so a send's hold is in the send's
/// own body: the shape does not move with the size of the caller (kui-tokio
/// pins its wake and notify the same way, F-497 S3).
#[inline(always)]
#[allow(clippy::inline_always)]
pub fn wake(waker: Waker) {
    if let Some(waker) = HELD.with(|held| held.hold(waker)) {
        waker.wake();
    }
}

/// Something in this process defers wakes: kui-tokio calls it when it makes
/// an outbox. Until then, the host's loop opens no scope.
pub fn enable() {
    STATE.fetch_or(USED, Ordering::Relaxed);
}

/// Whether the host's loop should open scopes: something defers, and the
/// deferral is not switched off. One relaxed load.
#[must_use]
pub fn enabled() -> bool {
    STATE.load(Ordering::Relaxed) == USED
}

/// Switch the deferral off (`true`) or back on, for the whole process. This
/// is for a reading that compares the deferred wake with the direct one. A
/// scope already open keeps holding until it ends.
pub fn set_off(off: bool) {
    if off {
        STATE.fetch_or(OFF, Ordering::Relaxed);
    } else {
        STATE.fetch_and(!OFF, Ordering::Relaxed);
    }
}

/// Open a scope on this thread: [`wake`] holds wakers until it drops.
///
/// A scope opened while another is open on the thread owns nothing. The
/// outer scope still holds, and only it wakes when it ends. A scope opened
/// inside a drain (from a `wake()`) owns nothing either, and its wakes are
/// made at once.
pub fn scope() -> Scope {
    let held = HELD.with(|held| {
        if held.active.get() || held.draining.get() {
            return None;
        }
        held.active.set(true);
        held.scopes.set(held.scopes.get() + 1);
        Some(std::ptr::from_ref(held))
    });
    Scope {
        held,
        _same_thread: PhantomData,
        #[cfg(feature = "metrics")]
        end: Cell::new(Exit::Unwind),
    }
}

/// Wake what this thread holds when `room` allows it.
///
/// `room` receives the number held and says whether there is time to wake
/// them all. The scope stays open. Returns whether anything was woken. With
/// nothing held this is one thread-local access and a branch.
pub fn flush_if(room: impl FnOnce(usize) -> bool) -> bool {
    HELD.with(|held| {
        let len = held.len.get();
        if len == 0 || !room(len) {
            return false;
        }
        held.flushed_in_hold.set(held.flushed_in_hold.get() + 1);
        #[cfg(feature = "metrics")]
        held.count(Exit::Hold);
        held.drain()
    })
}

/// The ways a held waker goes out: where its drain ran (F-584).
///
/// The host's loop names the end of each iteration (`Scope::end_as`); with
/// `metrics` each drain counts what it wakes under one of these (`exits`).
/// Without `metrics` nothing uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Exit {
    /// Inside the paced present's hold, which had room ([`flush_if`]).
    Hold,
    /// Right after the frame's present call returned ([`Scope::flush`]).
    Call,
    /// At the scope's end, in an iteration that built no frame and ingested
    /// nothing: its event handlers ran, and it parked or stepped on.
    NoFrame,
    /// At the scope's end, after a frame that built clean: it had nothing
    /// to present, so neither the hold nor the call ran.
    Clean,
    /// At the scope's end, after a frame whose drawable acquire failed.
    AcquireFailed,
    /// At the scope's end, after a frame whose present call failed.
    PresentFailed,
    /// At the scope's end, after a frame that presented: wakes made after
    /// its present call's flush (the frame's bookkeeping, the core's
    /// `presented_call`).
    Presented,
    /// At the scope's end, after a covered window's ingest.
    Ingest,
    /// At the scope's end, with no end named: on the host's loop, an
    /// iteration that unwound (a test build; release builds abort). A scope
    /// opened outside the loop (a test's own) ends here too.
    Unwind,
}

impl Exit {
    /// Every exit, in index order.
    pub const ALL: [Self; 9] = [
        Self::Hold,
        Self::Call,
        Self::NoFrame,
        Self::Clean,
        Self::AcquireFailed,
        Self::PresentFailed,
        Self::Presented,
        Self::Ingest,
        Self::Unwind,
    ];
}

/// Wakers woken on this thread, by [`Exit`] (`metrics`).
#[cfg(feature = "metrics")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Exits([u64; Exit::ALL.len()]);

#[cfg(feature = "metrics")]
impl Exits {
    /// Wakers woken at `exit`.
    #[must_use]
    pub const fn get(&self, exit: Exit) -> u64 {
        self.0[exit as usize]
    }

    /// Wakers woken, at every exit: [`Counts::deferred`] less
    /// [`Counts::held`].
    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.iter().sum()
    }

    /// The wakers woken since `before`, a reading on the same thread.
    #[must_use]
    pub fn since(&self, before: &Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] - before.0[i]))
    }
}

/// This thread's [`Exits`] (`metrics`).
#[cfg(feature = "metrics")]
#[must_use]
pub fn exits() -> Exits {
    HELD.with(|held| Exits(std::array::from_fn(|i| held.woken[i].get())))
}

/// What this thread's deferral has done, for tests and readings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Wakers held by a scope.
    pub deferred: u64,
    /// Wakes made at once because every slot was taken.
    pub overflowed: u64,
    /// Wakes made at once outside a scope on a thread marked
    /// [`FramePath::Ui`]: app code the loop runs outside its scope (the
    /// rehover in its wake check, its teardown). Only wakes that come through
    /// [`wake`] are seen (kui-tokio's outboxes and calls), not a tokio
    /// spawn's or a cancel's.
    ///
    /// Counted in every build, not only with `metrics` or `testing`: the
    /// count costs one more thread-local read, only on a wake made at once,
    /// which pays a tokio wake (microseconds) anyway; a held wake and an idle
    /// frame never read it. The window probe's release build asserts it.
    pub direct_on_ui: u64,
    /// Drains inside a paced present's hold ([`flush_if`]).
    pub flushed_in_hold: u64,
    /// Scopes opened that own their wakers (a nested scope is not counted).
    pub scopes: u64,
    /// Wakers held now.
    pub held: usize,
}

/// This thread's [`Counts`].
#[must_use]
pub fn counts() -> Counts {
    HELD.with(|held| Counts {
        deferred: held.deferred.get(),
        overflowed: held.overflowed.get(),
        direct_on_ui: held.direct_on_ui.get(),
        flushed_in_hold: held.flushed_in_hold.get(),
        scopes: held.scopes.get(),
        held: held.len.get(),
    })
}

/// An open scope ([`scope`]). When it drops, it closes and wakes every waker
/// it held. It stays on the thread that opened it: it is neither `Send`
/// ```compile_fail
/// fn send<T: Send>(_: T) {}
/// send(kui_types::wake_defer::scope());
/// ```
/// nor `Sync`:
/// ```compile_fail
/// fn share<T: Sync>(_: &T) {}
/// share(&kui_types::wake_defer::scope());
/// ```
/// while the same calls with a `Send + Sync` value compile:
/// ```
/// fn send<T: Send>(_: T) {}
/// fn share<T: Sync>(_: &T) {}
/// send(kui_types::wake_defer::counts());
/// share(&kui_types::wake_defer::counts());
/// ```
#[must_use = "the scope holds wakes only while it is alive"]
#[derive(Debug)]
pub struct Scope {
    /// This thread's held wakers, when this scope owns them; `None` for a
    /// nested scope. The pointer is to this thread's thread-local, which
    /// lives as long as the thread, and the scope never leaves the thread.
    held: Option<*const Held>,
    _same_thread: PhantomData<*const ()>,
    /// Where the wakers still held at the scope's end are counted
    /// (`metrics`): [`Exit::Unwind`] until the owner names its end.
    #[cfg(feature = "metrics")]
    end: Cell<Exit>,
}

impl Scope {
    /// Wake what the scope holds now, and keep it open. One branch when it
    /// holds nothing; no thread-local access.
    pub fn flush(&self) -> bool {
        self.held.is_some_and(|held| {
            // SAFETY: the pointer is this thread's thread-local (see the
            // field), read on the thread that owns it.
            let held = unsafe { &*held };
            #[cfg(feature = "metrics")]
            held.count(Exit::Call);
            held.drain()
        })
    }

    /// Count what the scope still holds when it ends under `exit`
    /// (`metrics`). The host's loop names its iteration's end just before
    /// it returns; a scope that drops with no end named (an unwind) counts
    /// under [`Exit::Unwind`]. The last name wins.
    #[cfg(feature = "metrics")]
    pub fn end_as(&self, exit: Exit) {
        self.end.set(exit);
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(held) = self.held {
            // SAFETY: as in `flush`.
            let held = unsafe { &*held };
            held.active.set(false);
            #[cfg(feature = "metrics")]
            held.count(self.end.get());
            held.drain();
        }
    }
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("len", &self.len.get())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::task::Wake;

    /// A waker that counts its wakes.
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn counter() -> (Arc<Count>, Waker) {
        let count = Arc::new(Count(AtomicUsize::new(0)));
        (Arc::clone(&count), Waker::from(count))
    }

    fn woken(count: &Count) -> usize {
        count.0.load(Ordering::Relaxed)
    }

    // Each test runs on its own thread (libtest's default), so the
    // thread-local starts clean.

    #[test]
    fn a_wake_outside_a_scope_is_made_at_once() {
        let (count, waker) = counter();
        wake(waker);
        assert_eq!(woken(&count), 1);
        assert_eq!(counts().deferred, 0);
    }

    #[test]
    fn a_scope_holds_a_wake_until_it_ends() {
        let (count, waker) = counter();
        let open = scope();
        wake(waker);
        assert_eq!(woken(&count), 0, "held while the scope is open");
        assert_eq!(counts().held, 1);
        drop(open);
        assert_eq!(woken(&count), 1, "woken when the scope ends");
        assert_eq!(counts().held, 0);
        assert_eq!(counts().deferred, 1);
    }

    #[test]
    fn a_wake_after_the_scope_ends_is_made_at_once() {
        drop(scope());
        let (count, waker) = counter();
        wake(waker);
        assert_eq!(woken(&count), 1);
    }

    #[test]
    fn a_wake_past_the_slots_is_made_at_once_and_counted() {
        let open = scope();
        let held: Vec<_> = (0..CAPACITY)
            .map(|_| {
                let (count, waker) = counter();
                wake(waker);
                count
            })
            .collect();
        let (extra, waker) = counter();
        wake(waker);
        assert_eq!(woken(&extra), 1, "the one past the slots");
        assert_eq!(counts().overflowed, 1);
        assert!(held.iter().all(|count| woken(count) == 0));
        drop(open);
        assert!(held.iter().all(|count| woken(count) == 1));
    }

    #[test]
    fn a_nested_scope_owns_nothing() {
        let (count, waker) = counter();
        let outer = scope();
        let inner = scope();
        wake(waker);
        drop(inner);
        assert_eq!(woken(&count), 0, "the inner scope's end wakes nothing");
        let (later, waker) = counter();
        wake(waker);
        assert_eq!(woken(&later), 0, "the outer scope still holds");
        drop(outer);
        assert_eq!((woken(&count), woken(&later)), (1, 1));
        assert_eq!(counts().scopes, 1, "only the outer scope is counted");
    }

    #[test]
    fn a_flush_wakes_what_is_held_and_keeps_the_scope() {
        let open = scope();
        let (count, waker) = counter();
        wake(waker);
        assert!(!flush_if(|_| false), "no room: nothing woken");
        assert_eq!(woken(&count), 0);
        assert!(flush_if(|held| held == 1));
        assert_eq!(woken(&count), 1);
        assert_eq!(counts().flushed_in_hold, 1);
        let (later, waker) = counter();
        wake(waker);
        assert_eq!(woken(&later), 0, "still held after the flush");
        assert!(open.flush());
        assert_eq!(woken(&later), 1);
        assert!(!open.flush(), "nothing left");
        assert!(!flush_if(|_| true), "nothing left");
    }

    /// A waker whose wake makes another wake through this module.
    struct Again(Waker);

    impl Wake for Again {
        fn wake(self: Arc<Self>) {
            wake(self.0.clone());
        }
    }

    /// A waker whose wake opens a scope and wakes `0` inside it.
    struct InScope(Waker);

    impl Wake for InScope {
        fn wake(self: Arc<Self>) {
            let _inner = scope();
            wake(self.0.clone());
        }
    }

    #[test]
    fn a_scope_opened_inside_a_drain_owns_nothing() {
        for in_hold in [false, true] {
            let (inner, waker) = counter();
            let (later, later_waker) = counter();
            let mut open = Some(scope());
            wake(Waker::from(Arc::new(InScope(waker))));
            wake(later_waker);
            let scopes = counts().scopes;
            if in_hold {
                assert!(flush_if(|_| true));
            } else {
                drop(open.take());
            }
            assert_eq!(woken(&inner), 1, "the inner scope's wake, at once");
            assert_eq!(woken(&later), 1, "the slot after it, still woken");
            assert_eq!(counts().held, 0);
            assert_eq!(counts().scopes, scopes, "the inner scope is not counted");
            if let Some(open) = open {
                let (after, waker) = counter();
                wake(waker);
                assert_eq!(woken(&after), 0, "the outer scope still holds");
                drop(open);
                assert_eq!(woken(&after), 1);
            }
        }
    }

    #[test]
    fn a_wake_made_inside_a_drain_is_made_at_once() {
        for in_hold in [false, true] {
            let (count, inner) = counter();
            let open = scope();
            wake(Waker::from(Arc::new(Again(inner))));
            if in_hold {
                assert!(flush_if(|_| true));
                assert_eq!(woken(&count), 1, "inside the flush, at once");
                assert_eq!(counts().held, 0);
                drop(open);
            } else {
                drop(open);
                assert_eq!(woken(&count), 1, "inside the scope's end, at once");
            }
            assert_eq!(counts().held, 0);
        }
    }

    /// A waker whose wake panics.
    struct Panics;

    impl Wake for Panics {
        fn wake(self: Arc<Self>) {
            panic!("a wake that unwinds");
        }
    }

    #[test]
    fn a_wake_that_unwinds_leaves_nothing_held() {
        let (count, waker) = counter();
        let unwound = std::panic::catch_unwind(|| {
            let _open = scope();
            wake(Waker::from(Arc::new(Panics)));
            wake(waker);
        });
        assert!(unwound.is_err());
        assert_eq!(woken(&count), 1, "the waker after the one that unwound");
        assert_eq!(counts().held, 0);
        let (after, waker) = counter();
        wake(waker);
        assert_eq!(woken(&after), 1, "no scope is left open");
    }

    #[test]
    fn a_direct_wake_on_a_ui_thread_is_counted() {
        let _ui = FramePath::Ui.enter();
        let (count, waker) = counter();
        wake(waker);
        assert_eq!(woken(&count), 1);
        assert_eq!(counts().direct_on_ui, 1);
        let open = scope();
        let (_held, waker) = counter();
        wake(waker);
        drop(open);
        assert_eq!(counts().direct_on_ui, 1, "a held wake is not counted");
    }

    /// `metrics` (F-584): each drain counts what it wakes under one exit,
    /// so the exits add up to the wakers held: in the hold, after the call,
    /// at the end the owner named (the last name wins), at an unnamed end
    /// and on an unwind. An empty drain and a nested scope's name add
    /// nothing.
    #[cfg(feature = "metrics")]
    #[test]
    fn every_held_waker_is_counted_once_at_the_exit_it_went_out_by() {
        let before = (counts(), exits());
        let held_one = || {
            let (count, waker) = counter();
            wake(waker);
            count
        };
        let open = scope();
        let in_hold = held_one();
        assert!(flush_if(|_| true));
        let after_call = [held_one(), held_one()];
        assert!(open.flush());
        assert!(!open.flush(), "an empty drain");
        let inner = scope();
        inner.end_as(Exit::Ingest);
        drop(inner);
        let at_end = [held_one(), held_one(), held_one()];
        open.end_as(Exit::Presented);
        open.end_as(Exit::Clean);
        drop(open);
        let unnamed = {
            let _open = scope();
            held_one()
        };
        // The loop names its end only as it returns: an unwind leaves the
        // scope unnamed.
        let (unwound, waker) = counter();
        let caught = std::panic::catch_unwind(|| {
            let _open = scope();
            wake(waker);
            panic!("an iteration that unwinds");
        });
        assert!(caught.is_err());
        let mut all = std::iter::once(&in_hold)
            .chain(&after_call)
            .chain(&at_end)
            .chain([&unnamed, &unwound]);
        assert!(all.all(|count| woken(count) == 1), "each woken once");
        let exits = exits().since(&before.1);
        let deferred = counts().deferred - before.0.deferred;
        assert_eq!(
            Exit::ALL.map(|exit| exits.get(exit)),
            [1, 2, 0, 3, 0, 0, 0, 0, 2],
            "{exits:?}"
        );
        assert_eq!((exits.total(), deferred, counts().held), (8, 8, 0));
    }

    /// `Exit::ALL` lists each exit at its own discriminant. The counters
    /// are sized by `ALL.len()` and indexed by `exit as usize`; a reader
    /// that walks `ALL` would read a swapped pair's counts under each
    /// other's names (F-584).
    #[test]
    fn every_exit_is_listed_at_its_own_index() {
        for (index, exit) in Exit::ALL.into_iter().enumerate() {
            assert_eq!(exit as usize, index, "{exit:?} is listed at {index}");
        }
        assert_eq!(Exit::ALL.len(), Exit::Unwind as usize + 1, "Unwind is last");
    }

    #[test]
    fn the_switch_turns_the_loops_scopes_off() {
        // The process-wide state: this test alone writes it.
        enable();
        assert!(enabled());
        set_off(true);
        assert!(!enabled());
        set_off(false);
        assert!(enabled());
    }
}
