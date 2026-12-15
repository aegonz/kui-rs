//! The word a window's frame thread and its link thread's hook hand each
//! paced frame's pre-warm over with (F-841 D8), and the frame thread's side
//! of it.
//!
//! **A ticket names a start.** A frame's start can move after the link
//! thread took its mark and before the hook claims it. A hook that claimed
//! by frame would commit for the start the frame left, and the loop would
//! reckon that commit from the new one: told warm, its GPU asleep (F-877).
//! So the word holds a ticket. The loop takes a new one for each arming and
//! for each move of an armed start, gives it out for one start only, and
//! the link's mark carries it to the hook. A hook whose ticket the word no
//! longer holds claims and misses nothing.
//!
//! **Protocol.** The loop alone changes the ticket ([`StartMarks`]):
//!
//! - It arms a ticket with a store, when the hook has nothing left to do
//!   with the one before: that one's frame started and any commit under way
//!   then has ended, or the hook committed or missed it, or the loop took
//!   it back.
//! - It moves an armed start to a new ticket with a compare-and-swap. Lost,
//!   the hook claimed or missed the old one first, and the loop keeps the
//!   start it gave that one out for.
//! - It swaps the frame's start in, and reads what the hook had done. A
//!   commit still under way is waited for on the word, before the frame's
//!   first submit. A frame that builds nothing to present submits nothing,
//!   and waits at its end, before the next frame is armed: a hook still on
//!   its way to the buffer takes its own (F-914). A wait that gives up
//!   leaves that hook free to take the next frame's buffer, the hang
//!   guard's cost, as its commit landing after the first submit is.
//!
//! The hook claims an armed ticket with a compare-and-swap, commits, and
//! releases it with another ([`PrewarmLatch::commit`]), so a frame that
//! started first is never committed for after, and a ticket is committed
//! for once at most. Whenever the word says that a ticket is being, or was,
//! committed for, [`StartMarks`] holds the start that commit is for.
//!
//! loom models the protocol (`tests/loom_prewarm.rs`), with this source
//! included by path; under `cfg(all(test, loom))` it takes loom's atomics
//! and `Arc`, and [`StartMarks::wait_ended`] reads no clock.

use std::time::{Duration, Instant};

#[cfg(all(test, loom))]
use loom::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
#[cfg(not(all(test, loom)))]
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use kui_frame::link_thread::PREWARM_MAX_LEAD;

/// The least time the GPU stays awake after its last work: F-822's probe
/// read an idle step between 1 and 2 ms (a frame 1 ms after the last
/// started 0.07 ms late, one 2 ms after 0.32 ms). A lower bound.
pub const GPU_AWAKE_MIN: Duration = Duration::from_millis(1);

/// How long after the GPU last had work a frame's start still counts as
/// warm (F-841, manager ruling 2026-12-13): [`GPU_AWAKE_MIN`] less the
/// hook's longest lead ([`PREWARM_MAX_LEAD`]).
///
/// A warmed frame whose start moves later than the start its pre-warm was
/// committed for by less than this keeps it, not armed again: the commit
/// came at most [`PREWARM_MAX_LEAD`] before the old start, so the new one
/// is less than [`GPU_AWAKE_MIN`] after it. Past this, a pre-warm committed
/// for a start the frame left counts for nothing at its decide, and a
/// frame starting this long after the window's previous frame is
/// predicted to leave the GPU is told unwarmed. The frame's start to its
/// first submit comes out of the same span, as it does out of a fresh
/// pre-warm's, so a frame kept, or told warm at its decide, with a long
/// build can find the GPU asleep: kept frames are counted
/// ([`PrewarmCounts::kept_warm`](super::PrewarmCounts::kept_warm)), and P2
/// reads late starts against the build.
pub const KEEP_WARM: Duration = GPU_AWAKE_MIN.saturating_sub(PREWARM_MAX_LEAD);

/// The phases of one ticket, in the word's low bits. They fill
/// [`BITS`](phase::BITS): there is no ninth.
mod phase {
    /// Nothing armed (none yet, or the loop took it back).
    pub const IDLE: u64 = 0;
    /// Armed: the hook may claim it.
    pub const ARMED: u64 = 1;
    /// Claimed by the hook, its commit under way.
    pub const COMMITTING: u64 = 2;
    /// Committed (or the hook found the last pre-warm still on the GPU).
    pub const WARMED: u64 = 3;
    /// The hook came and did not commit (too near or past its start, no
    /// buffer, forced), and counted why.
    pub const MISSED: u64 = 4;
    /// Its frame started.
    pub const STARTED: u64 = 5;
    /// Its frame started during the commit, which has ended: it warmed.
    pub const ENDED_WARM: u64 = 6;
    /// The same, and it did not (no buffer).
    pub const ENDED_COLD: u64 = 7;
    pub const BITS: u32 = 3;
    pub const MASK: u64 = (1 << BITS) - 1;
}

/// The bits of a ticket under its frame's number: 65,536 armings and moves
/// of one frame before its tickets run into the next frame's, which is
/// armed past them then ([`StartMarks::arm`]). The frame has the 45 left.
const MOVE_BITS: u32 = 16;

/// The frame `ticket` was armed for.
#[must_use]
pub const fn ticket_frame(ticket: u64) -> u64 {
    ticket >> MOVE_BITS
}

/// The latch's word for `ticket` in `state` (a [`phase`]).
const fn word(ticket: u64, state: u64) -> u64 {
    (ticket << phase::BITS) | state
}

/// The word the frame thread and the hook share (module doc), and the
/// hook's side of it. The frame thread's is [`StartMarks`].
#[derive(Debug, Default)]
pub struct PrewarmLatch {
    word: AtomicU64,
}

impl PrewarmLatch {
    /// A latch with nothing armed.
    #[cfg(not(all(test, loom)))]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            word: AtomicU64::new(phase::IDLE),
        }
    }

    /// `from` to `to`, words both, or the word found instead.
    fn swap(&self, from: u64, to: u64) -> Result<(), u64> {
        self.word
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .map(drop)
    }

    fn swap_phase(&self, ticket: u64, from: u64, to: u64) -> bool {
        self.swap(word(ticket, from), word(ticket, to)).is_ok()
    }

    /// Hook: claim `ticket`, run `commit` (which says whether it warmed),
    /// and release it on every way out, unwinding included. Whether it was
    /// claimed: not when its frame started, its start moved, it was taken
    /// back, or the hook had come for it already.
    ///
    /// `commit` lets go of what it shares with the frame thread before it
    /// returns: released, the frame goes on.
    pub fn commit(&self, ticket: u64, commit: impl FnOnce() -> bool) -> bool {
        /// Released cold if the commit unwinds, so the frame's wait ends
        /// (the link thread aborts on a panic; a test's hook need not).
        struct Release<'a> {
            latch: &'a PrewarmLatch,
            ticket: u64,
            warm: bool,
        }

        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.latch.release(self.ticket, self.warm);
            }
        }

        if !self.claim(ticket) {
            return false;
        }
        let mut release = Release {
            latch: self,
            ticket,
            warm: false,
        };
        release.warm = commit();
        true
    }

    /// Hook: armed `ticket` goes without a commit (too near or past its
    /// start, or forced). Whether it was armed, so the cause is counted
    /// once.
    pub fn miss(&self, ticket: u64) -> bool {
        self.swap_phase(ticket, phase::ARMED, phase::MISSED)
    }

    /// [`Self::commit`]'s claim. After it the loop neither moves nor takes
    /// back the ticket.
    pub(crate) fn claim(&self, ticket: u64) -> bool {
        self.swap_phase(ticket, phase::ARMED, phase::COMMITTING)
    }

    /// [`Self::commit`]'s release: the commit for claimed `ticket` ended,
    /// `warm` (committed, or the last pre-warm still on the GPU) or not (no
    /// buffer). A frame that started meanwhile waits for this. One that gave
    /// up waiting and armed another ticket is left alone.
    pub(crate) fn release(&self, ticket: u64, warm: bool) {
        let (ended, under_a_frame) = if warm {
            (phase::WARMED, phase::ENDED_WARM)
        } else {
            (phase::MISSED, phase::ENDED_COLD)
        };
        if !self.swap_phase(ticket, phase::COMMITTING, ended) {
            self.swap_phase(ticket, phase::STARTED, under_a_frame);
        }
    }

    /// Whether the word is still `ticket`'s (the models).
    #[cfg(all(test, loom))]
    pub(crate) fn holds(&self, ticket: u64) -> bool {
        self.word.load(Ordering::Acquire) >> phase::BITS == ticket
    }

    /// Whether `ticket`'s frame started, its commit under way or none
    /// (tests).
    #[cfg(test)]
    pub(crate) fn started(&self, ticket: u64) -> bool {
        self.word.load(Ordering::Acquire) == word(ticket, phase::STARTED)
    }

    /// Whether `ticket`'s commit ended, warm, after its frame started
    /// (tests).
    #[cfg(test)]
    pub(crate) fn ended_warm(&self, ticket: u64) -> bool {
        self.word.load(Ordering::Acquire) == word(ticket, phase::ENDED_WARM)
    }
}

/// How the next frame reaches the GPU, as its decide is told
/// ([`StartMarks::told`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// Its pre-warm was committed, or is being committed now, for a start
    /// less than [`KEEP_WARM`] before; or nothing is armed for it, and the
    /// pacer planned it so.
    Warm,
    /// Its pre-warm was for a start [`KEEP_WARM`] or more before: the GPU
    /// may have gone back to sleep, also where the hook has yet to say that
    /// its commit ended.
    Gone,
    /// Armed, and not committed for.
    Unwarmed,
}

/// What the loop arms on its link for the next frame's start
/// ([`StartMarks::plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartMark {
    /// The start, marked with this ticket: the hook is to run for it.
    Marked(u64),
    /// The start, armed plain.
    Plain,
    /// The start, armed plain: the frame keeps the pre-warm committed for
    /// the start it left, less than [`KEEP_WARM`] before this one.
    Kept,
    /// A wake at this instant, the start the frame left, and not at its new
    /// one: the hook is committing for it now, and the frame can be armed
    /// again only once that has ended. The link thread runs the hook, so
    /// what is armed meanwhile fires on a pass after it: the wake comes once
    /// the commit has ended, and the start is planned again then.
    Rewake(Instant),
}

/// How a frame found its pre-warm when it started ([`StartMarks::start`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    /// Not armed for it (the pacer said no, or the window has none): told
    /// warm, and nothing to count.
    NotArmed,
    /// Committed for it: warm.
    Warmed,
    /// Its commit is under way: warm once [`StartMarks::wait_ended`]
    /// returns, before the frame's first submit.
    Committing,
    /// Armed and not committed: unwarmed; `counted` when the hook found it
    /// and counted why.
    Unwarmed {
        /// The hook counted the cause.
        counted: bool,
    },
}

/// The frame thread's side of a [`PrewarmLatch`]: the ticket it holds and
/// the start that ticket was given out for (module doc).
///
/// Between [`Self::arm`] and [`Self::start`] the ticket is the next
/// frame's.
#[derive(Debug)]
pub struct StartMarks {
    latch: Arc<PrewarmLatch>,
    /// The word's ticket: this side is its only writer.
    ticket: u64,
    /// The start the ticket was given out for, `None` until it is. It stays
    /// for as long as the ticket does, whatever becomes of the link's mark:
    /// a hook that took the mark was given this start.
    given: Option<Instant>,
    /// The marked starts that moved (`metrics`).
    #[cfg(feature = "metrics")]
    pub(super) moves: Moves,
}

/// What became of the marked starts that moved (`metrics`).
#[cfg(feature = "metrics")]
#[derive(Debug)]
pub(super) struct Moves {
    /// Moved to a new ticket: the old start's hook finds nothing to do.
    pub(super) won: u64,
    /// The hook had claimed or missed the old start first.
    pub(super) lost: u64,
    /// Those of [`Self::lost`] that asked for a wake after the commit under
    /// way ([`StartMark::Rewake`]).
    pub(super) rewakes: u64,
    /// The last one lost, by the ticket it kept and its new start: planned
    /// again at every wake, it counts once.
    last: Option<(u64, Instant)>,
}

#[cfg(feature = "metrics")]
impl Moves {
    const NONE: Self = Self {
        won: 0,
        lost: 0,
        rewakes: 0,
        last: None,
    };

    fn lose(&mut self, ticket: u64, at: Instant, rewake: bool) {
        if self.last.replace((ticket, at)) != Some((ticket, at)) {
            self.lost += 1;
            self.rewakes += u64::from(rewake);
        }
    }
}

impl StartMarks {
    /// The frame thread's side of `latch`, which is new.
    #[must_use]
    pub const fn new(latch: Arc<PrewarmLatch>) -> Self {
        Self {
            latch,
            ticket: 0,
            given: None,
            #[cfg(feature = "metrics")]
            moves: Moves::NONE,
        }
    }

    /// The ticket's phase: one load.
    #[inline]
    fn phase(&self) -> u64 {
        self.own(self.latch.word.load(Ordering::Acquire))
    }

    /// The phase of `word`, which holds this side's ticket: only the loop
    /// changes it. Read as warm, a ticket lost would go unseen, so debug
    /// builds check it, and the models, which run optimized.
    #[inline]
    fn own(&self, word: u64) -> u64 {
        if cfg!(any(debug_assertions, all(test, loom))) {
            assert_eq!(word >> phase::BITS, self.ticket, "the loop's ticket");
        }
        word & phase::MASK
    }

    /// Arm `frame`'s pre-warm, its buffer filled first, with a ticket
    /// nobody holds.
    ///
    /// A plain store: a hook that comes late for an older ticket fails
    /// against the new word, and so does one that releases late, its frame
    /// having built nothing, or given up its wait.
    pub fn arm(&mut self, frame: u64) {
        self.ticket = (self.ticket + 1).max(frame << MOVE_BITS);
        self.given = None;
        let armed = word(self.ticket, phase::ARMED);
        #[cfg(not(all(test, loom)))]
        self.latch.word.store(armed, Ordering::Release);
        // A late release's swap that found the older word comes before this
        // store in the word's one order: nothing lies between what a swap
        // read and what it wrote. loom does not know that of a plain store,
        // and could read the release's word after it.
        #[cfg(all(test, loom))]
        self.latch.word.swap(armed, Ordering::Release);
    }

    /// Give the ticket out for the start `at`.
    const fn give(&mut self, at: Instant) -> StartMark {
        self.given = Some(at);
        StartMark::Marked(self.ticket)
    }

    /// The next frame, `frame`, starts at `at`: what to arm on the link.
    ///
    /// The start the ticket was given out for is marked with it again,
    /// whatever the hook did: it finds nothing more to do. Otherwise the
    /// start is marked unless the GPU is `busy` with the previous frame
    /// where the hook would commit. A frame not armed is armed here if a
    /// pre-warm is `wanted` and a buffer is ready (`fill`). One whose
    /// commit was for a start too long before this one is armed again while
    /// one is wanted: at once where the commit has ended, and after a wake
    /// where it has not ([`StartMark::Rewake`]).
    #[inline]
    pub fn plan(
        &mut self,
        frame: u64,
        at: Instant,
        wanted: impl FnOnce() -> bool,
        fill: impl FnOnce() -> bool,
        busy: impl FnOnce() -> bool,
    ) -> StartMark {
        let phase = self.phase();
        if !matches!(phase, phase::ARMED..=phase::MISSED) {
            return self.plan_unarmed(frame, at, wanted, fill, busy);
        }
        if self.given == Some(at) {
            return StartMark::Marked(self.ticket);
        }
        if busy() {
            return StartMark::Plain;
        }
        match self.given {
            // The arming's first start: nobody else holds its ticket.
            None => self.give(at),
            Some(given) => self.replan(frame, phase, given, at, wanted, fill),
        }
    }

    /// [`Self::plan`] for a frame not armed at its frame's end: the pacer
    /// held the pre-warm off then (a trip, the host's switch), no buffer
    /// was ready, or the window parked and took it back.
    #[cold]
    fn plan_unarmed(
        &mut self,
        frame: u64,
        at: Instant,
        wanted: impl FnOnce() -> bool,
        fill: impl FnOnce() -> bool,
        busy: impl FnOnce() -> bool,
    ) -> StartMark {
        if !wanted() || !fill() {
            return StartMark::Plain;
        }
        self.arm(frame);
        if busy() {
            return StartMark::Plain;
        }
        self.give(at)
    }

    /// [`Self::plan`] for a start that moved from `given` to `at`.
    #[cold]
    fn replan(
        &mut self,
        frame: u64,
        mut phase: u64,
        given: Instant,
        at: Instant,
        wanted: impl FnOnce() -> bool,
        fill: impl FnOnce() -> bool,
    ) -> StartMark {
        if phase == phase::ARMED {
            let moved = self.latch.swap(
                word(self.ticket, phase::ARMED),
                word(self.ticket + 1, phase::ARMED),
            );
            match moved {
                Ok(()) => {
                    self.ticket += 1;
                    #[cfg(feature = "metrics")]
                    {
                        self.moves.won += 1;
                    }
                    return self.give(at);
                }
                // The hook was first: the ticket is the old start's still.
                Err(now) => phase = self.own(now),
            }
        }
        let (kept, wanted) = (at < given + KEEP_WARM, wanted());
        let rewake = phase == phase::COMMITTING && !kept && wanted;
        #[cfg(feature = "metrics")]
        self.moves.lose(self.ticket, at, rewake);
        match phase {
            _ if rewake => StartMark::Rewake(given),
            phase::COMMITTING => StartMark::Plain,
            phase::WARMED if kept => StartMark::Kept,
            // Committed or missed for a start that has gone.
            _ => {
                self.cool(frame, phase, || wanted, fill);
                if wanted {
                    self.give(at)
                } else {
                    StartMark::Plain
                }
            }
        }
    }

    /// What the next frame's decide at `now` is told.
    #[inline]
    #[must_use]
    pub fn told(&self, now: Instant) -> Told {
        match self.phase() {
            phase::ARMED | phase::MISSED => Told::Unwarmed,
            phase::COMMITTING | phase::WARMED
                if self.given.is_none_or(|given| now >= given + KEEP_WARM) =>
            {
                Told::Gone
            }
            _ => Told::Warm,
        }
    }

    /// The next frame's pre-warm is not wanted any more (the pacer switched
    /// it off, or the GPU is busy with the previous frame): told warm from
    /// here, and no hook claims it. Whether it was armed, and neither
    /// claimed nor missed, so a cause the hook counted is not counted
    /// again.
    pub fn disarm(&self) -> bool {
        self.latch
            .swap_phase(self.ticket, phase::ARMED, phase::IDLE)
            || {
                self.latch
                    .swap_phase(self.ticket, phase::MISSED, phase::IDLE);
                false
            }
    }

    /// The window parked with nothing due: a pre-warm committed or missed
    /// for a start that did not come has gone cold. `frame` is armed again
    /// where one is `wanted`, its buffer filled first (`fill`), and is told
    /// warm from here where none is. One not claimed stays armed, and one
    /// whose commit is under way is left to end.
    #[inline]
    pub fn park(&mut self, frame: u64, wanted: impl FnOnce() -> bool, fill: impl FnOnce() -> bool) {
        let phase = self.phase();
        if matches!(phase, phase::WARMED | phase::MISSED) {
            self.cool(frame, phase, wanted, fill);
        }
    }

    /// The frame's pre-warm is spent, committed (`phase` WARMED) or missed
    /// for a start that did not come: `frame` is armed again if one is
    /// `wanted`, its buffer filled first (one not ready is the hook's to
    /// count), and told warm from here if not.
    #[cold]
    fn cool(
        &mut self,
        frame: u64,
        phase: u64,
        wanted: impl FnOnce() -> bool,
        fill: impl FnOnce() -> bool,
    ) {
        if wanted() {
            fill();
            self.arm(frame);
        } else {
            self.latch.swap_phase(self.ticket, phase, phase::IDLE);
        }
    }

    /// The pacer started the next frame: how it found its pre-warm. After
    /// this the hook can no longer claim it.
    pub fn start(&self) -> Started {
        let old = self
            .latch
            .word
            .swap(word(self.ticket, phase::STARTED), Ordering::AcqRel);
        match self.own(old) {
            phase::WARMED => Started::Warmed,
            phase::COMMITTING => Started::Committing,
            phase::ARMED => Started::Unwarmed { counted: false },
            phase::MISSED => Started::Unwarmed { counted: true },
            _ => Started::NotArmed,
        }
    }

    /// After [`Self::start`] said [`Started::Committing`] and before the
    /// frame's first submit: wait until the hook's commit has ended (one
    /// Metal call), at most `bound` past its spins
    /// ([`COMMIT_WAIT_MAX`](super::COMMIT_WAIT_MAX) in a window). Whether it
    /// warmed, or `None` when the wait gave up.
    #[must_use]
    pub fn wait_ended(&self, bound: Duration) -> Option<bool> {
        let mut turns = Turns::new(bound);
        loop {
            match self.phase() {
                phase::ENDED_WARM => return Some(true),
                phase::ENDED_COLD => return Some(false),
                _ if turns.next() => {}
                _ => return None,
            }
        }
    }

    /// The latch, for its hook's side.
    #[must_use]
    pub const fn latch(&self) -> &Arc<PrewarmLatch> {
        &self.latch
    }

    /// The ticket (tests, which play the hook).
    #[cfg(test)]
    pub(crate) const fn ticket(&self) -> u64 {
        self.ticket
    }

    /// The start the ticket was given out for (tests).
    #[cfg(test)]
    pub(crate) const fn given(&self) -> Option<Instant> {
        self.given
    }

    /// Whether the next frame is armed, whatever the hook did with it
    /// (tests).
    #[cfg(test)]
    pub(crate) fn armed(&self) -> bool {
        matches!(self.phase(), phase::ARMED..=phase::MISSED)
    }

    /// Whether the hook committed for it, and no more (the models).
    #[cfg(all(test, loom))]
    pub(crate) fn warmed(&self) -> bool {
        self.phase() == phase::WARMED
    }

    /// Whether it is armed and the hook has yet to come for it (tests).
    #[cfg(test)]
    pub(crate) fn pending(&self) -> bool {
        self.phase() == phase::ARMED
    }
}

/// The turns of [`StartMarks::wait_ended`]: 1,024 spins, then yields until
/// the bound.
#[cfg(not(all(test, loom)))]
struct Turns {
    bound: Duration,
    spins: u32,
    until: Option<Instant>,
}

#[cfg(not(all(test, loom)))]
impl Turns {
    const fn new(bound: Duration) -> Self {
        Self {
            bound,
            spins: 0,
            until: None,
        }
    }

    /// Whether to look again.
    fn next(&mut self) -> bool {
        if self.spins < 1024 {
            self.spins += 1;
            std::hint::spin_loop();
            return true;
        }
        let now = Instant::now();
        if *self.until.get_or_insert(now + self.bound) <= now {
            return false;
        }
        std::thread::yield_now();
        true
    }
}

/// The same for a model, which has no clock: a bound of zero gives up at
/// the first look, any other never. A zero bound gives up without a yield:
/// loom runs the other threads after a yield until they block or end, so
/// a wait that yielded would only ever give up on a hook that had returned,
/// and never while it still holds the buffer.
#[cfg(all(test, loom))]
struct Turns(Duration);

#[cfg(all(test, loom))]
impl Turns {
    const fn new(bound: Duration) -> Self {
        Self(bound)
    }

    fn next(&mut self) -> bool {
        if self.0.is_zero() {
            return false;
        }
        loom::thread::yield_now();
        true
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;

    use super::super::COMMIT_WAIT_MAX;
    use super::*;

    /// A frame thread's side with nothing armed, and a start for it.
    fn new() -> (StartMarks, Instant) {
        let marks = StartMarks::new(Arc::new(PrewarmLatch::new()));
        (marks, Instant::now())
    }

    /// `marks` with `frame` armed and its start `at` given out. The ticket.
    fn marked(marks: &mut StartMarks, frame: u64, at: Instant) -> u64 {
        marks.arm(frame);
        let mark = marks.plan(frame, at, || true, || true, || false);
        let StartMark::Marked(ticket) = mark else {
            panic!("{mark:?}");
        };
        assert_eq!(ticket_frame(ticket), frame);
        ticket
    }

    /// The start planned at `at`, the pre-warm wanted, a buffer ready and
    /// the GPU idle.
    fn plan(marks: &mut StartMarks, at: Instant) -> StartMark {
        let frame = ticket_frame(marks.ticket());
        marks.plan(frame, at, || true, || true, || false)
    }

    /// An armed frame reads unwarmed until the hook claims it; claimed and
    /// committed, it reads warm for [`KEEP_WARM`] after its start, then
    /// gone, and starts warmed. Nothing armed reads warm.
    #[test]
    fn an_armed_frame_reads_unwarmed_until_the_hook_claims_it() {
        let (mut marks, at) = new();
        assert_eq!(marks.told(at), Told::Warm, "nothing armed");
        assert_eq!(marks.start(), Started::NotArmed);
        let ticket = marked(&mut marks, 5, at);
        assert!(marks.armed());
        assert_eq!(marks.told(at), Told::Unwarmed);
        let latch = Arc::clone(marks.latch());
        assert!(latch.claim(ticket));
        for committing in [true, false] {
            assert_eq!(marks.told(at), Told::Warm);
            let last = at + KEEP_WARM - Duration::from_nanos(1);
            assert_eq!(marks.told(last), Told::Warm, "{committing}");
            assert_eq!(marks.told(at + KEEP_WARM), Told::Gone, "{committing}");
            if committing {
                assert!(!latch.claim(ticket), "claimed once");
                latch.release(ticket, true);
            }
        }
        assert_eq!(marks.start(), Started::Warmed);
        assert!(!marks.armed());
        assert!(
            !latch.claim(ticket) && !latch.miss(ticket),
            "started: the hook does nothing"
        );
    }

    /// A frame that starts before the hook claims it is never committed for
    /// after; a hook for a frame the loop has left does nothing.
    #[test]
    fn a_frame_that_starts_first_is_never_claimed_after() {
        let (mut marks, at) = new();
        let stale = marked(&mut marks, 3, at);
        assert_eq!(marks.start(), Started::Unwarmed { counted: false });
        let latch = Arc::clone(marks.latch());
        assert!(!latch.commit(stale, || panic!("committed")));
        assert!(!latch.miss(stale));
        marked(&mut marks, 4, at);
        assert!(!latch.claim(stale) && !latch.miss(stale), "a stale hook");
        assert_eq!(marks.told(at), Told::Unwarmed);
    }

    /// The hook's miss is counted once and reads unwarmed; a frame whose
    /// commit made nothing reads the same, counted.
    #[test]
    fn a_missed_frame_is_counted_once_and_reads_unwarmed() {
        let (mut marks, at) = new();
        let latch = Arc::clone(marks.latch());
        let ticket = marked(&mut marks, 2, at);
        assert!(latch.miss(ticket));
        assert!(!latch.miss(ticket), "once");
        assert!(!latch.claim(ticket), "a missed frame is not claimed");
        assert_eq!(marks.told(at), Told::Unwarmed);
        assert_eq!(marks.start(), Started::Unwarmed { counted: true });
        let ticket = marked(&mut marks, 3, at);
        assert!(latch.commit(ticket, || false), "claimed");
        assert_eq!(marks.told(at), Told::Unwarmed);
        assert_eq!(marks.start(), Started::Unwarmed { counted: true });
    }

    /// A commit that unwinds is released cold, so a frame that waits for it
    /// goes on.
    #[test]
    fn a_commit_that_unwinds_is_released_cold() {
        let (mut marks, at) = new();
        let ticket = marked(&mut marks, 2, at);
        let latch = Arc::clone(marks.latch());
        let hook = std::thread::spawn(move || {
            latch.commit(ticket, || std::panic::resume_unwind(Box::new(())))
        });
        assert!(hook.join().is_err());
        assert_eq!(marks.start(), Started::Unwarmed { counted: true });
    }

    /// Disarmed, an armed or missed frame reads warm and starts not armed;
    /// a committing or committed one stays warm.
    #[test]
    fn a_disarmed_frame_is_told_warm() {
        let (mut marks, at) = new();
        let latch = Arc::clone(marks.latch());
        let ticket = marked(&mut marks, 4, at);
        assert!(marks.disarm());
        assert_eq!(marks.told(at), Told::Warm);
        assert!(!latch.claim(ticket) && !marks.armed());
        assert_eq!(marks.start(), Started::NotArmed);
        let ticket = marked(&mut marks, 5, at);
        assert!(latch.miss(ticket));
        assert!(
            !marks.disarm(),
            "a missed frame too, its cause counted once"
        );
        assert_eq!(marks.told(at), Told::Warm);
        assert_eq!(marks.start(), Started::NotArmed);
        let ticket = marked(&mut marks, 6, at);
        assert!(latch.claim(ticket));
        assert!(!marks.disarm(), "a commit under way is left to end");
        latch.release(ticket, true);
        assert!(!marks.disarm());
        assert_eq!(marks.start(), Started::Warmed);
    }

    /// One start, one ticket: the start it was given out for is marked with
    /// it again whatever the hook did, an armed start that moves takes a
    /// new one, and so does a frame committed or missed for a start that
    /// has gone. A commit under way, or for a start less than
    /// [`KEEP_WARM`] before the new one, keeps its own: a start past that
    /// asks for a wake once the commit has ended.
    #[test]
    fn each_start_is_given_a_ticket_of_its_own() {
        let (mut marks, at) = new();
        let latch = Arc::clone(marks.latch());
        let first = marked(&mut marks, 7, at);
        assert_eq!(plan(&mut marks, at), StartMark::Marked(first));
        let near = at + Duration::from_nanos(1);
        assert_eq!(plan(&mut marks, near), StartMark::Marked(first + 1));
        assert!(!latch.claim(first), "the start left");
        assert!(latch.claim(first + 1));
        let late = near + KEEP_WARM;
        let kept = late - Duration::from_nanos(1);
        assert_eq!(plan(&mut marks, late), StartMark::Rewake(near), "under way");
        assert_eq!(plan(&mut marks, kept), StartMark::Plain, "and covered");
        assert_eq!(plan(&mut marks, near), StartMark::Marked(first + 1));
        latch.release(first + 1, true);
        assert_eq!(plan(&mut marks, near), StartMark::Marked(first + 1));
        assert_eq!(plan(&mut marks, kept), StartMark::Kept);
        assert_eq!(plan(&mut marks, late), StartMark::Marked(first + 2));
        assert_eq!(marks.told(late), Told::Unwarmed, "armed again");
        assert!(latch.miss(first + 2));
        assert_eq!(plan(&mut marks, late), StartMark::Marked(first + 2));
        assert_eq!(marks.told(late), Told::Unwarmed, "left missed");
        assert_eq!(plan(&mut marks, kept), StartMark::Marked(first + 3));
        assert!(latch.claim(first + 3), "armed again");
    }

    /// With no pre-warm wanted any more, a start that moves past what its
    /// commit covers is armed plain, nothing filled: no wake is asked for
    /// while the commit is under way, and once it has ended, or where the
    /// hook missed, the frame is told warm from there. A start the commit
    /// covers keeps it.
    #[test]
    fn a_start_that_moves_with_no_prewarm_wanted_is_armed_plain() {
        let no = || -> bool { panic!("asked") };
        for warm in [true, false] {
            let (mut marks, at) = new();
            let latch = Arc::clone(marks.latch());
            let ticket = marked(&mut marks, 2, at);
            let gone = at + KEEP_WARM;
            let off = |marks: &mut StartMarks, at| marks.plan(2, at, || false, no, || false);
            assert!(latch.claim(ticket));
            assert_eq!(off(&mut marks, gone), StartMark::Plain, "under way");
            latch.release(ticket, warm);
            if warm {
                let near = gone - Duration::from_nanos(1);
                assert_eq!(off(&mut marks, near), StartMark::Kept);
            }
            assert_eq!(off(&mut marks, gone), StartMark::Plain);
            assert_eq!(marks.told(gone), Told::Warm);
            assert_eq!(marks.start(), Started::NotArmed);
        }
    }

    /// Each start that moved is counted once, however often it is planned
    /// again: won, its old ticket's hook came too late, or lost to the
    /// hook, with a wake asked for or not.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_start_that_moves_is_counted_once() {
        let (mut marks, at) = new();
        let latch = Arc::clone(marks.latch());
        let first = marked(&mut marks, 2, at);
        let counts = |marks: &StartMarks| (marks.moves.won, marks.moves.lost, marks.moves.rewakes);
        let near = at + Duration::from_nanos(1);
        plan(&mut marks, near);
        assert_eq!(counts(&marks), (1, 0, 0));
        assert!(latch.claim(first + 1));
        for _ in 0..3 {
            plan(&mut marks, near + KEEP_WARM / 2);
        }
        assert_eq!(counts(&marks), (1, 1, 0), "covered");
        for _ in 0..3 {
            plan(&mut marks, near + KEEP_WARM);
        }
        assert_eq!(counts(&marks), (1, 2, 1), "a wake asked for");
        latch.release(first + 1, true);
        plan(&mut marks, near + KEEP_WARM);
        assert_eq!(counts(&marks), (1, 2, 1), "armed after it");
        assert!(latch.miss(first + 2));
        plan(&mut marks, near + KEEP_WARM * 2);
        assert_eq!(counts(&marks), (1, 3, 1), "missed for the start it left");
    }

    /// A start that comes with nothing armed arms the frame where a
    /// pre-warm is wanted and a buffer ready; a busy GPU leaves it armed
    /// and its ticket given out for nothing. What is not needed is not
    /// asked: an armed frame fills nothing, and the same start asks for
    /// nothing at all.
    #[test]
    fn an_unarmed_frame_is_armed_at_its_start() {
        let (mut marks, at) = new();
        let no = || -> bool { panic!("asked") };
        assert_eq!(marks.plan(1, at, || false, no, no), StartMark::Plain);
        assert_eq!(marks.plan(1, at, || true, || false, no), StartMark::Plain);
        assert!(!marks.armed());
        let busy = marks.plan(1, at, || true, || true, || true);
        assert_eq!(busy, StartMark::Plain);
        assert!(marks.pending());
        assert_eq!(marks.given(), None);
        let marked = marks.plan(1, at, no, no, || false);
        assert_eq!(marked, StartMark::Marked(marks.ticket()));
        assert_eq!(marks.plan(1, at, no, no, no), marked);
        let later = at + KEEP_WARM;
        assert_eq!(marks.plan(1, later, no, no, || true), StartMark::Plain);
        assert_eq!(marks.given(), Some(at), "the ticket is still that one's");
    }

    /// The tickets of a frame whose starts move past the bits it has under
    /// its number run into the next frame's, which is armed past them:
    /// none is ever given out twice.
    #[test]
    fn a_ticket_is_never_given_out_twice() {
        let (mut marks, at) = new();
        let mut last = marked(&mut marks, 1, at);
        for step in 1..=(1 << MOVE_BITS) + 1 {
            let mark = plan(&mut marks, at + Duration::from_nanos(step));
            assert_eq!(mark, StartMark::Marked(last + 1));
            last += 1;
        }
        assert_eq!(ticket_frame(last), 2, "past its own");
        marks.start();
        marks.arm(2);
        assert_eq!(marks.ticket(), last + 1);
        marks.start();
        marks.arm(3);
        assert_eq!(marks.ticket(), 3 << MOVE_BITS, "its own again");
    }

    /// Parked, a committed or missed frame is armed again with a ticket
    /// given out for nothing, its buffer filled first, or told warm where
    /// no pre-warm is wanted; an armed or committing one is left as it is.
    #[test]
    fn a_parked_frame_is_armed_again_once_spent() {
        let no = || -> bool { panic!("asked") };
        for (warm, wanted) in [(true, true), (true, false), (false, true), (false, false)] {
            let (mut marks, at) = new();
            let latch = Arc::clone(marks.latch());
            let ticket = marked(&mut marks, 2, at);
            marks.park(2, no, no);
            assert!(marks.pending() && marks.given() == Some(at));
            assert!(latch.claim(ticket));
            marks.park(2, no, no);
            latch.release(ticket, warm);
            let mut filled = false;
            marks.park(
                2,
                || wanted,
                || {
                    filled = true;
                    assert!(!latch.claim(ticket + 1), "armed before its fill");
                    true
                },
            );
            assert_eq!((marks.pending(), filled), (wanted, wanted));
            if wanted {
                assert_eq!((marks.ticket(), marks.given()), (ticket + 1, None));
            } else {
                assert_eq!(marks.told(at), Told::Warm);
                assert_eq!(marks.start(), Started::NotArmed);
            }
        }
    }

    /// A frame armed again after its commit waits for its next commit, not
    /// the first one's end: the wait gives up after its bound while the
    /// second commit is under way, and reads it once it ends. A commit
    /// that ended without warming reads cold, and one released after its
    /// frame gave up and the next was armed changes nothing.
    #[test]
    fn a_frame_armed_again_waits_for_its_next_commit() {
        let (mut marks, at) = new();
        let latch = Arc::clone(marks.latch());
        let ticket = marked(&mut marks, 2, at);
        assert!(latch.commit(ticket, || true));
        let later = at + KEEP_WARM;
        assert_eq!(plan(&mut marks, later), StartMark::Marked(ticket + 1));
        assert!(latch.claim(ticket + 1), "claimed again");
        assert_eq!(marks.start(), Started::Committing);
        let waited = Instant::now();
        assert_eq!(
            marks.wait_ended(COMMIT_WAIT_MAX),
            None,
            "the second commit is under way"
        );
        assert!(waited.elapsed() >= COMMIT_WAIT_MAX);
        latch.release(ticket + 1, true);
        assert_eq!(marks.wait_ended(COMMIT_WAIT_MAX), Some(true));
        let ticket = marked(&mut marks, 3, at);
        assert!(latch.claim(ticket));
        assert_eq!(marks.start(), Started::Committing);
        latch.release(ticket, false);
        assert_eq!(marks.wait_ended(COMMIT_WAIT_MAX), Some(false), "ended cold");
        let ticket = marked(&mut marks, 4, at);
        assert!(latch.claim(ticket));
        assert_eq!(marks.start(), Started::Committing);
        assert_eq!(marks.wait_ended(Duration::ZERO), None, "gave up");
        marks.arm(5);
        latch.release(ticket, true);
        assert!(marks.pending(), "a late release");
        assert_eq!(marks.told(at), Told::Unwarmed);
    }

    /// Both orders, raced: the hook claims and commits while the frame
    /// starts. Claimed, the frame starts committing (and waits for the
    /// commit's end before it goes on) or warmed; not claimed, it starts
    /// unwarmed and the hook never commits for it after.
    #[test]
    fn a_frame_and_its_hook_race_to_one_outcome() {
        const FRAMES: u64 = 2_000;
        let (mut marks, at) = new();
        let barrier = Arc::new(Barrier::new(2));
        let committed = Arc::new(AtomicBool::new(false));
        let hook = {
            let (latch, barrier, committed) = (
                Arc::clone(marks.latch()),
                Arc::clone(&barrier),
                Arc::clone(&committed),
            );
            std::thread::spawn(move || {
                let mut claims = 0_u64;
                for frame in 1..=FRAMES {
                    barrier.wait();
                    claims += u64::from(latch.commit(frame << MOVE_BITS, || {
                        committed.store(true, Ordering::SeqCst);
                        true
                    }));
                    barrier.wait();
                }
                claims
            })
        };
        let mut outcomes = [0_u64; 3];
        for frame in 1..=FRAMES {
            committed.store(false, Ordering::SeqCst);
            assert_eq!(marked(&mut marks, frame, at), frame << MOVE_BITS);
            barrier.wait();
            let started = marks.start();
            match started {
                Started::Committing => {
                    // A loaded machine can hold the hook's thread longer
                    // than a window's bound.
                    let ended = marks.wait_ended(Duration::from_secs(10));
                    assert_eq!(ended, Some(true), "frame {frame}'s commit ends");
                    assert!(
                        committed.load(Ordering::SeqCst),
                        "frame {frame} went on mid-commit"
                    );
                    outcomes[0] += 1;
                }
                Started::Warmed => outcomes[1] += 1,
                Started::Unwarmed { counted: false } => outcomes[2] += 1,
                other => panic!("frame {frame} started {other:?}"),
            }
            barrier.wait();
            let claimed = committed.load(Ordering::SeqCst);
            assert_eq!(
                claimed,
                started != Started::Unwarmed { counted: false },
                "frame {frame}: claimed {claimed}, started {started:?}"
            );
        }
        let claims = hook.join().expect("the hook thread");
        assert_eq!(claims, outcomes[0] + outcomes[1], "{outcomes:?}");
    }
}
