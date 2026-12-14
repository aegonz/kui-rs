//! The word a window's frame thread and its link thread's hook hand each
//! paced frame's pre-warm over with (F-841 D8).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_frame::Warmth;

/// The phases of one frame's pre-warm in a [`PrewarmLatch`]'s word, below
/// the frame's number.
mod phase {
    /// No frame armed (or the frame was disarmed).
    pub const IDLE: u64 = 0;
    /// Armed: the hook may claim it.
    pub const ARMED: u64 = 1;
    /// Claimed by the hook, its commit under way.
    pub const COMMITTING: u64 = 2;
    /// Committed (or found the GPU still busy with the last pre-warm).
    pub const WARMED: u64 = 3;
    /// The hook found it and did not commit (too near or past its start, no
    /// buffer, forced), and counted why.
    pub const MISSED: u64 = 4;
    /// The frame started.
    pub const STARTED: u64 = 5;
    pub const BITS: u32 = 3;
    pub const MASK: u64 = (1 << BITS) - 1;
}

/// The latch's word for `frame` in `state` (a [`phase`]).
const fn word(frame: u64, state: u64) -> u64 {
    (frame << phase::BITS) | state
}

/// How a frame found its pre-warm when it started ([`PrewarmLatch::start`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    /// Not armed for it (the pacer said no, or the window has none): told
    /// warm, and nothing to count.
    NotArmed,
    /// Committed for it: warm.
    Warmed,
    /// Its commit is under way: warm once [`PrewarmLatch::wait_committed`]
    /// returns, before the frame's first submit.
    Committing,
    /// Armed and not committed: unwarmed; `counted` when the hook found it
    /// and counted why.
    Unwarmed {
        /// The hook counted the cause.
        counted: bool,
    },
}

/// The word a window's frame thread and its link thread's hook hand each
/// paced frame's pre-warm over with (F-841 D8).
///
/// It holds the frame's number and its phase, beside the number of the
/// last frame whose commit ended.
///
/// The frame thread arms frame `k` after the previous frame's present call
/// ([`Self::arm`]), reads it at each decide with a load ([`Self::warmth`]),
/// and swaps in its start once the pacer starts it ([`Self::start`]). The
/// hook claims an armed frame with a compare-and-swap ([`Self::claim`]), so
/// a frame that started first is never committed after, and a frame is
/// committed once at most. Every transition names its frame, so a hook
/// that runs for a frame the loop has left does nothing.
#[derive(Debug, Default)]
pub struct PrewarmLatch {
    word: AtomicU64,
    /// The frame whose commit ended last, shifted up one bit, with whether
    /// it warmed in the low bit; 0 for none (frames number from 1). A
    /// frame armed again lowers it below itself ([`Self::rearm`]), so its
    /// next commit is waited for anew.
    done: AtomicU64,
}

impl PrewarmLatch {
    /// A latch with no frame armed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            word: AtomicU64::new(phase::IDLE),
            done: AtomicU64::new(0),
        }
    }

    fn of(&self, frame: u64) -> Option<u64> {
        let now = self.word.load(Ordering::Acquire);
        (now >> phase::BITS == frame).then_some(now & phase::MASK)
    }

    fn swap_phase(&self, frame: u64, from: u64, to: u64) -> bool {
        self.word
            .compare_exchange(
                word(frame, from),
                word(frame, to),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Frame thread: arm `frame`, whose buffer is ready, for the hook. A
    /// plain store: `frame` is new to the hook, which can hold no claim of
    /// it, and a claim of an earlier frame fails against the new word.
    pub fn arm(&self, frame: u64) {
        self.word
            .store(word(frame, phase::ARMED), Ordering::Release);
    }

    /// Frame thread: whether `frame` was armed (in any phase before its
    /// start), so its start is marked on the link.
    #[must_use]
    pub fn armed(&self, frame: u64) -> bool {
        self.of(frame).is_some_and(|phase| {
            matches!(
                phase,
                phase::ARMED | phase::COMMITTING | phase::WARMED | phase::MISSED
            )
        })
    }

    /// Frame thread, at a decide: armed and not committed reads
    /// [`Warmth::Unwarmed`]; anything else [`Warmth::Warm`] (committed or
    /// committing, not armed, another frame's word). One load.
    #[inline]
    #[must_use]
    pub fn warmth(&self, frame: u64) -> Warmth {
        match self.of(frame) {
            Some(phase::ARMED | phase::MISSED) => Warmth::Unwarmed,
            _ => Warmth::Warm,
        }
    }

    /// Frame thread: `frame`'s pre-warm is not wanted any more (the pacer
    /// switched it off, or the GPU is busy with the previous frame): told
    /// warm from here. Whether it was armed and not claimed or missed, so
    /// a cause the hook counted is not counted again.
    pub fn disarm(&self, frame: u64) -> bool {
        self.swap_phase(frame, phase::ARMED, phase::IDLE) || {
            self.swap_phase(frame, phase::MISSED, phase::IDLE);
            false
        }
    }

    /// Frame thread: `frame`'s pre-warm was committed for a start that has
    /// gone (the window parked with nothing due, or the pre-warm was
    /// switched off): told warm from here, nothing armed.
    pub fn retire(&self, frame: u64) {
        if !self.disarm(frame) {
            self.swap_phase(frame, phase::WARMED, phase::IDLE);
        }
    }

    /// Frame thread: whether `frame`'s pre-warm was committed or missed
    /// (the hook is done with it), so a new start arms it again.
    #[must_use]
    pub fn spent(&self, frame: u64) -> bool {
        matches!(self.of(frame), Some(phase::WARMED | phase::MISSED))
    }

    /// Frame thread: whether `frame`'s pre-warm was committed.
    #[must_use]
    pub fn warmed(&self, frame: u64) -> bool {
        self.of(frame) == Some(phase::WARMED)
    }

    /// Frame thread: `frame`'s start was planned again (marked anew), or
    /// the window went idle before it: a pre-warm committed or missed for
    /// the old start no longer covers it, so it is armed again for the
    /// hook, its buffer ready (the caller filled it first). Whether it was.
    pub fn rearm(&self, frame: u64) -> bool {
        if !self.spent(frame) {
            return false;
        }
        // The hook is done with `frame` in either phase: its next commit
        // of it is waited for anew (D8).
        self.done.store((frame - 1) << 1, Ordering::Release);
        self.swap_phase(frame, phase::WARMED, phase::ARMED)
            || self.swap_phase(frame, phase::MISSED, phase::ARMED)
    }

    /// Frame thread, when the pacer starts `frame`: how it found its
    /// pre-warm. After this the hook can no longer claim it.
    pub fn start(&self, frame: u64) -> Started {
        let old = self
            .word
            .swap(word(frame, phase::STARTED), Ordering::AcqRel);
        if old >> phase::BITS != frame {
            return Started::NotArmed;
        }
        match old & phase::MASK {
            phase::WARMED => Started::Warmed,
            phase::COMMITTING => Started::Committing,
            phase::ARMED => Started::Unwarmed { counted: false },
            phase::MISSED => Started::Unwarmed { counted: true },
            _ => Started::NotArmed,
        }
    }

    /// Frame thread, after [`Self::start`] said [`Started::Committing`] and
    /// before the frame's first submit: wait until the hook's commit of
    /// `frame` has ended (one Metal call), at most `bound` past its spins
    /// ([`COMMIT_WAIT_MAX`] in a window). Whether it warmed, or `None` when
    /// the wait gave up.
    pub fn wait_committed(&self, frame: u64, bound: Duration) -> Option<bool> {
        let mut spins = 0_u32;
        let mut until = None;
        loop {
            let done = self.done.load(Ordering::Acquire);
            if done >> 1 >= frame {
                return Some(done >> 1 > frame || done & 1 == 1);
            }
            if spins < 1024 {
                spins += 1;
                std::hint::spin_loop();
                continue;
            }
            let now = Instant::now();
            if *until.get_or_insert(now + bound) <= now {
                return None;
            }
            std::thread::yield_now();
        }
    }

    /// The frame whose commit ended last (tests).
    #[cfg(test)]
    pub(crate) fn last_committed(&self) -> u64 {
        self.done.load(Ordering::Acquire) >> 1
    }

    /// Whether `frame` has started (tests).
    #[cfg(test)]
    pub(crate) fn started(&self, frame: u64) -> bool {
        self.of(frame) == Some(phase::STARTED)
    }

    /// Frame thread: whether `frame` is armed and not claimed, so the
    /// hook has yet to run for it.
    #[must_use]
    pub fn pending(&self, frame: u64) -> bool {
        self.of(frame) == Some(phase::ARMED)
    }

    /// Frame thread: whether the hook claimed `frame` and its commit has
    /// not ended.
    #[must_use]
    pub fn committing(&self, frame: u64) -> bool {
        self.of(frame) == Some(phase::COMMITTING)
    }

    /// Hook: claim armed `frame` for its commit. `false` when it is not
    /// armed: started, planned again, disarmed, or another frame.
    pub fn claim(&self, frame: u64) -> bool {
        self.swap_phase(frame, phase::ARMED, phase::COMMITTING)
    }

    /// Hook: the commit of claimed `frame` ended, `warm` (committed, or the
    /// last pre-warm still on the GPU) or not (no buffer). A release that
    /// comes after a later frame's (a wait that gave up) lowers nothing.
    pub fn release(&self, frame: u64, warm: bool) {
        self.done
            .fetch_max((frame << 1) | u64::from(warm), Ordering::AcqRel);
        let to = if warm { phase::WARMED } else { phase::MISSED };
        self.swap_phase(frame, phase::COMMITTING, to);
    }

    /// Hook: armed `frame` goes without a commit (too near or past its
    /// start, or forced). Whether it was armed, so the cause is counted
    /// once.
    pub fn miss(&self, frame: u64) -> bool {
        self.swap_phase(frame, phase::ARMED, phase::MISSED)
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    use kui_frame::Warmth;

    use super::super::COMMIT_WAIT_MAX;
    use super::{PrewarmLatch, Started};

    /// An armed frame reads unwarmed until the hook claims it; claimed and
    /// committed, it reads warm and starts warmed. Another frame's word
    /// reads warm and starts not armed.
    #[test]
    fn an_armed_frame_reads_unwarmed_until_the_hook_claims_it() {
        let latch = PrewarmLatch::new();
        assert_eq!(latch.warmth(1), Warmth::Warm, "nothing armed");
        latch.arm(5);
        assert!(latch.armed(5) && !latch.armed(6));
        assert_eq!(latch.warmth(5), Warmth::Unwarmed);
        assert_eq!(latch.warmth(6), Warmth::Warm, "another frame's word");
        assert!(latch.claim(5));
        assert_eq!(latch.warmth(5), Warmth::Warm, "committing reads warm");
        assert!(!latch.claim(5), "claimed once");
        latch.release(5, true);
        assert_eq!(latch.warmth(5), Warmth::Warm);
        assert_eq!(latch.start(5), Started::Warmed);
        assert!(
            !latch.claim(5) && !latch.miss(5),
            "started: the hook does nothing"
        );
        assert_eq!(latch.start(6), Started::NotArmed);
    }

    /// A frame that starts before the hook claims it is never committed
    /// after; a hook for a frame the loop has left does nothing.
    #[test]
    fn a_frame_that_starts_first_is_never_claimed_after() {
        let latch = PrewarmLatch::new();
        latch.arm(3);
        assert_eq!(latch.start(3), Started::Unwarmed { counted: false });
        assert!(!latch.claim(3));
        assert!(!latch.miss(3));
        latch.arm(4);
        assert!(!latch.claim(3), "a stale hook");
        assert_eq!(latch.warmth(4), Warmth::Unwarmed);
    }

    /// The hook's miss is counted once and reads unwarmed; a frame whose
    /// claimed commit made nothing reads the same, counted.
    #[test]
    fn a_missed_frame_is_counted_once_and_reads_unwarmed() {
        let latch = PrewarmLatch::new();
        latch.arm(2);
        assert!(latch.miss(2));
        assert!(!latch.miss(2), "once");
        assert!(!latch.claim(2), "a missed frame is not claimed");
        assert_eq!(latch.warmth(2), Warmth::Unwarmed);
        assert_eq!(latch.start(2), Started::Unwarmed { counted: true });
        latch.arm(3);
        assert!(latch.claim(3));
        latch.release(3, false);
        assert_eq!(latch.warmth(3), Warmth::Unwarmed);
        assert_eq!(latch.start(3), Started::Unwarmed { counted: true });
    }

    /// Disarmed, an armed or missed frame reads warm and starts not armed;
    /// a committing or committed one stays warm.
    #[test]
    fn a_disarmed_frame_is_told_warm() {
        let latch = PrewarmLatch::new();
        latch.arm(4);
        assert!(latch.disarm(4));
        assert_eq!(latch.warmth(4), Warmth::Warm);
        assert!(!latch.claim(4) && !latch.armed(4));
        assert_eq!(latch.start(4), Started::NotArmed);
        latch.arm(5);
        assert!(latch.miss(5));
        assert!(
            !latch.disarm(5),
            "a missed frame too, its cause counted once"
        );
        assert_eq!(latch.warmth(5), Warmth::Warm);
        assert_eq!(latch.start(5), Started::NotArmed);
        latch.arm(6);
        assert!(latch.claim(6));
        assert!(!latch.disarm(6), "a commit under way is left to end");
        latch.release(6, true);
        assert!(!latch.disarm(6));
        assert_eq!(latch.start(6), Started::Warmed);
    }

    /// Armed again, a committed or missed frame reads unwarmed and can be
    /// claimed again; an armed or committing one is left as it is.
    #[test]
    fn a_committed_or_missed_frame_can_be_armed_again() {
        let latch = PrewarmLatch::new();
        latch.arm(2);
        assert!(!latch.rearm(2), "already armed");
        assert!(latch.claim(2));
        assert!(!latch.rearm(2), "committing");
        latch.release(2, true);
        assert!(latch.rearm(2));
        assert_eq!(latch.warmth(2), Warmth::Unwarmed);
        assert!(latch.miss(2));
        assert!(latch.rearm(2));
        assert!(latch.claim(2), "claimed again");
        assert!(!latch.rearm(3), "another frame");
    }

    /// A frame armed again after its commit waits for its next commit, not
    /// the first one's end: the wait gives up after its bound while the
    /// second commit is under way, and reads it once it ends. A commit
    /// that ended without warming reads cold.
    #[test]
    fn a_frame_armed_again_waits_for_its_next_commit() {
        let latch = PrewarmLatch::new();
        latch.arm(2);
        assert!(latch.claim(2));
        latch.release(2, true);
        assert_eq!(latch.wait_committed(2, COMMIT_WAIT_MAX), Some(true));
        assert!(latch.rearm(2));
        assert!(latch.claim(2), "claimed again");
        assert_eq!(latch.start(2), Started::Committing);
        let waited = Instant::now();
        assert_eq!(
            latch.wait_committed(2, COMMIT_WAIT_MAX),
            None,
            "the second commit is under way"
        );
        assert!(waited.elapsed() >= COMMIT_WAIT_MAX);
        latch.release(2, true);
        assert_eq!(latch.wait_committed(2, COMMIT_WAIT_MAX), Some(true));
        latch.arm(3);
        assert!(latch.claim(3));
        assert_eq!(latch.start(3), Started::Committing);
        latch.release(3, false);
        assert_eq!(
            latch.wait_committed(3, COMMIT_WAIT_MAX),
            Some(false),
            "ended cold"
        );
        latch.release(2, true);
        assert_eq!(latch.last_committed(), 3, "a late release lowers nothing");
    }

    /// Retired, a committed, missed or armed frame reads warm and starts
    /// not armed.
    #[test]
    fn a_retired_frame_is_told_warm() {
        let latch = PrewarmLatch::new();
        for (frame, end) in [(2, Some(true)), (3, Some(false)), (4, None)] {
            latch.arm(frame);
            match end {
                Some(true) => {
                    assert!(latch.claim(frame));
                    latch.release(frame, true);
                    assert!(latch.warmed(frame));
                }
                Some(false) => assert!(latch.miss(frame)),
                None => {}
            }
            latch.retire(frame);
            assert_eq!(latch.warmth(frame), Warmth::Warm, "frame {frame}");
            assert!(!latch.armed(frame) && !latch.spent(frame), "frame {frame}");
            assert_eq!(latch.start(frame), Started::NotArmed, "frame {frame}");
        }
    }

    /// Both orders, raced: the hook claims and commits while the frame
    /// starts. Claimed, the frame starts committing (and waits for the
    /// commit's end before it goes on) or warmed; not claimed, it starts
    /// unwarmed and the hook never commits it after.
    #[test]
    fn a_frame_and_its_hook_race_to_one_outcome() {
        const FRAMES: u64 = 2_000;
        let latch = Arc::new(PrewarmLatch::new());
        let barrier = Arc::new(Barrier::new(2));
        let committed = Arc::new(AtomicBool::new(false));
        let hook = {
            let (latch, barrier, committed) = (
                Arc::clone(&latch),
                Arc::clone(&barrier),
                Arc::clone(&committed),
            );
            std::thread::spawn(move || {
                let mut claims = 0_u64;
                for frame in 1..=FRAMES {
                    barrier.wait();
                    if latch.claim(frame) {
                        claims += 1;
                        committed.store(true, Ordering::SeqCst);
                        latch.release(frame, true);
                    }
                    barrier.wait();
                }
                claims
            })
        };
        let mut outcomes = [0_u64; 3];
        for frame in 1..=FRAMES {
            committed.store(false, Ordering::SeqCst);
            latch.arm(frame);
            barrier.wait();
            let started = latch.start(frame);
            match started {
                Started::Committing => {
                    // A loaded machine can hold the hook's thread longer
                    // than a window's bound.
                    let ended = latch.wait_committed(frame, Duration::from_secs(10));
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
