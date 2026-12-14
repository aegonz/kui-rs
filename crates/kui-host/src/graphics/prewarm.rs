//! The GPU pre-warm (F-841): a few microseconds of GPU work committed just
//! before a planned frame, so that a GPU that went idle in the frame's slot
//! is awake when the frame's own work arrives.
//!
//! A paced frame leaves the GPU idle most of its slot, and the next frame's
//! work then starts late: 0.88 ms (p50) and 1.24 ms (p90) after its submit
//! returned in a presenting window (F-841 P0), all of it inside the frame's
//! G-time. A small pass committed a fraction of a millisecond before the
//! frame's submit wakes the GPU first (the F-822 probe; F-841 P1).
//!
//! Two halves, for the two threads that use them:
//!
//! - [`PrewarmEncoder`], the frame thread's: it encodes the next buffer off
//!   the frame's measured path (after the present call), into a 4-byte
//!   buffer of its own made once, so that committing it is all that is
//!   left to do.
//! - [`PrewarmSlot`], the committing thread's: it commits one buffer at a
//!   time and keeps at most one on the GPU (the cap: a buffer that finds the
//!   last one unfinished is handed back uncommitted). It reads only the
//!   last buffer's status: a finished one comes back out
//!   ([`FinishedPrewarm`]), so that reading its GPU span and releasing it
//!   run on the caller's chosen thread, not the committing one. Pre-warm
//!   buffers are never in [`super::gpu_completion::GpuCompletion`]'s books:
//!   they end no frame and carry no frame's id.
//!
//! The slot reads no clock and takes no lock. In release builds neither
//! half allocates in KUI (Metal allocates each command buffer, as it does
//! wgpu's own); in debug builds objc2's check of the fill's `NSRange`
//! argument allocates twice a fill. Off Metal nothing is made;
//! [`PrewarmCounts`] stays 0.
//!
//! Which thread commits, and when (F-841 D2, D8): the window's link thread,
//! through its frame-start hook ([`kui_frame::link_thread::FrameStartHook`]),
//! just before each paced frame its loop armed. [`PrewarmLatch`] is the one
//! word the two threads hand each frame's pre-warm over with, so it commits
//! before the frame's first buffer or not at all, and once a frame at most.
//! [`WindowPrewarm`] is the loop's side; on Metal, `metal_prewarm` makes it
//! with the hook to register on the window's link.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_frame::Warmth;
use kui_frame::link_thread::PREWARM_MAX_LEAD;

/// How long a frame that started while its pre-warm was being committed
/// waits for the commit before its first submit (F-841 D8): a hang guard.
///
/// A commit is one Metal call, tens of microseconds; past this the frame
/// submits, the pre-warm may land after its work, and the wait is counted
/// ([`PrewarmCounts::wait_timeouts`]).
pub const COMMIT_WAIT_MAX: Duration = Duration::from_micros(500);

/// How far ahead of a marked start the link thread's hook commits, as the
/// loop reckons it (F-841 D3, manager ruling 2026-12-13): the lead
/// measured on the link thread, plus a margin.
///
/// Three runs of 400 marks under load read it at 206 to 221 µs at the
/// median (182 to 187 µs at the 10th percentile; the hook runs on the pass
/// before the spin tail, [`PREWARM_MAX_LEAD`] ahead at most); 300 µs leaves
/// about 80 µs over the highest median for the G-time prediction's error.
/// Pre-registered for P2.
///
/// D3 skips a frame's pre-warm when the window's previous frame is
/// predicted still on the GPU this long before the frame's start, where the
/// hook would commit: the GPU is awake then, and a pre-warm queued behind
/// that frame wakes nothing. Larger, more frames skip a pre-warm that would
/// have kept the GPU awake longer; smaller, more commit one that does
/// nothing (one Metal call on the link thread). A skipped frame's GPU is
/// idle at most this long before its start (and the prediction's error),
/// well inside [`GPU_AWAKE_MIN`], whatever lead the hook would have had.
pub const HOOK_LEAD: Duration = Duration::from_micros(300);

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
/// ([`PrewarmCounts::kept_warm`]), and P2 reads late starts against the
/// build.
pub const KEEP_WARM: Duration = GPU_AWAKE_MIN.saturating_sub(PREWARM_MAX_LEAD);

/// Why a planned frame went without a pre-warm (F-841 D6). A frame not
/// warmed starts late on an idle GPU, so each cause is counted, by the
/// thread that knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unwarmed {
    /// The armed instant the frame started from was not marked as a frame
    /// start (a retry, a reading, the previous frame's call, a rest), or
    /// came [`KEEP_WARM`] or more after the start its pre-warm was
    /// committed for: the frame thread's count.
    NoMark,
    /// The link thread woke with less than the minimum lead left: the
    /// committing thread's.
    ShortLead,
    /// The link thread woke at or past the frame's start: the committing
    /// thread's.
    PastStart,
    /// The frame started before the pre-warm was claimed for it: the frame
    /// thread's.
    LostToFrame,
    /// No encoded buffer was ready: the committing thread's.
    NoBuffer,
    /// A measurement build's forced miss: the hook commits for one armed
    /// frame in a set number at most (`WindowPrewarm::set_forced_miss`,
    /// `metrics`), so the pacer's gate can be read tripping: the committing
    /// thread's.
    Forced,
}

impl Unwarmed {
    /// Every cause, in [`UnwarmedCounts`]' order.
    pub const ALL: [Self; 6] = [
        Self::NoMark,
        Self::ShortLead,
        Self::PastStart,
        Self::LostToFrame,
        Self::NoBuffer,
        Self::Forced,
    ];

    const fn index(self) -> usize {
        self as usize
    }
}

/// Planned frames that went without a pre-warm, by [`Unwarmed`] cause.
/// The hook's causes count per arming: a frame armed again, its start
/// planned again or after an idle park, can count once for each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnwarmedCounts([u64; Unwarmed::ALL.len()]);

impl UnwarmedCounts {
    /// Frames that went without one for `cause`.
    #[must_use]
    pub const fn get(&self, cause: Unwarmed) -> u64 {
        self.0[cause.index()]
    }

    /// Frames that went without one, for any cause.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.iter().sum()
    }

    /// Count one frame that went without one for `cause`.
    pub const fn note(&mut self, cause: Unwarmed) {
        self.0[cause.index()] += 1;
    }
}

/// What the pre-warm did (F-841 D6, and P3's GPU time).
///
/// Each thread keeps its own and writes only what it knows: the committing
/// thread the commits, the capped frames and its [`Unwarmed`] causes; the
/// frame thread the spans, the unread buffers, its causes and its start
/// waits. A readout adds them (`+`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrewarmCounts {
    /// Pre-warm buffers committed.
    pub committed: u64,
    /// Planned frames whose pre-warm found the last one unfinished (the
    /// cap), so committed none: the GPU still had the last one's work, so
    /// these are not [`Unwarmed`] frames.
    pub capped: u64,
    /// Finished buffers whose GPU span was read (completed and stamped).
    pub spans: u64,
    /// Their GPU spans' sum, ns.
    pub span_total_ns: u64,
    /// The longest of them, ns.
    pub span_max_ns: u64,
    /// Finished buffers that ended in error, or completed with no stamp.
    pub unread: u64,
    /// Planned frames that went without a pre-warm, by cause.
    pub unwarmed: UnwarmedCounts,
    /// Frames whose first submit waited for a pre-warm's commit to end
    /// (F-841 D8).
    pub start_waits: u64,
    /// Planned frames not warmed because the window's previous frame was
    /// predicted still on the GPU at their decide, or to have left it less
    /// than [`KEEP_WARM`] before (F-841 D3): warm frames, not [`Unwarmed`]
    /// ones.
    pub busy_skips: u64,
    /// Frames decided unwarmed whose pre-warm was claimed before they
    /// started: planned with a longer lead than they needed, the frame
    /// thread's.
    pub claimed_late: u64,
    /// Frames whose wait for a pre-warm's commit gave up after
    /// [`COMMIT_WAIT_MAX`]: the frame thread's.
    pub wait_timeouts: u64,
    /// Warmed frames whose start moved later by less than [`KEEP_WARM`]
    /// and kept their pre-warm: the frame thread's.
    pub kept_warm: u64,
    /// Frames that waited for a commit that ended without warming (no
    /// buffer): told warm, started cold; the frame thread's. A wait that
    /// gave up is counted in [`Self::wait_timeouts`].
    pub waited_cold: u64,
    /// Hooks that claimed a frame, and their time from the call to the
    /// commit's end, summed and longest, ns (manager ruling 2026-12-13:
    /// nothing fires on the link while a hook runs): the committing
    /// thread's.
    pub hooks: u64,
    pub hook_total_ns: u64,
    pub hook_max_ns: u64,
}

impl std::ops::Add for PrewarmCounts {
    type Output = Self;

    /// Two threads' counts together: summed, with the longer of their
    /// longest spans.
    fn add(self, other: Self) -> Self {
        let mut unwarmed = self.unwarmed;
        for (count, more) in unwarmed.0.iter_mut().zip(other.unwarmed.0) {
            *count += more;
        }
        Self {
            committed: self.committed + other.committed,
            capped: self.capped + other.capped,
            spans: self.spans + other.spans,
            span_total_ns: self.span_total_ns.saturating_add(other.span_total_ns),
            span_max_ns: self.span_max_ns.max(other.span_max_ns),
            unread: self.unread + other.unread,
            unwarmed,
            start_waits: self.start_waits + other.start_waits,
            busy_skips: self.busy_skips + other.busy_skips,
            claimed_late: self.claimed_late + other.claimed_late,
            wait_timeouts: self.wait_timeouts + other.wait_timeouts,
            kept_warm: self.kept_warm + other.kept_warm,
            waited_cold: self.waited_cold + other.waited_cold,
            hooks: self.hooks + other.hooks,
            hook_total_ns: self.hook_total_ns.saturating_add(other.hook_total_ns),
            hook_max_ns: self.hook_max_ns.max(other.hook_max_ns),
        }
    }
}

impl PrewarmCounts {
    /// Count a finished buffer's GPU span.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn note_span(&mut self, span: Duration) {
        let span_ns = u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        self.spans += 1;
        self.span_total_ns = self.span_total_ns.saturating_add(span_ns);
        self.span_max_ns = self.span_max_ns.max(span_ns);
    }
}

/// The work a pre-warm buffer carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrewarmWork {
    /// A blit that fills the encoder's 4-byte buffer: about 8 µs of GPU
    /// time, which wakes an idle GPU (F-841 P1's off-window read).
    #[default]
    Fill,
    /// A command buffer with no work. Metal retires it without waking the
    /// GPU (P1), so it is only a control.
    Empty,
}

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

/// The frame thread's source of pre-warm buffers: [`WindowPrewarm`]'s
/// half that encodes them.
pub trait PrewarmFeed: Send {
    /// Make sure a buffer waits for the next commit, encoding one if the
    /// last was committed; `false` when none could be made. Reads the
    /// finished pre-warms on the way. It never waits for the hook: while
    /// one holds what the two share, `false` (F-883).
    fn fill(&mut self) -> bool;

    /// What the feed and the hook counted.
    fn counts(&self) -> PrewarmCounts;

    /// Make the hook commit only for frames whose number `warm_one_in`
    /// divides, and miss the rest; 0 turns it off (`metrics`, F-841 P2's
    /// forced-miss control).
    #[cfg(feature = "metrics")]
    fn set_forced_miss(&self, warm_one_in: u64);
}

/// A window's GPU pre-warm, as its loop drives it (F-841): the latch it
/// shares with its link thread's hook, and the feed that encodes buffers.
pub struct WindowPrewarm {
    latch: Arc<PrewarmLatch>,
    feed: Box<dyn PrewarmFeed>,
    /// How long a frame waits for a commit under way: [`COMMIT_WAIT_MAX`].
    wait_max: Duration,
}

impl WindowPrewarm {
    /// The loop's side of a pre-warm whose hook commits through `latch`.
    #[must_use]
    pub fn new(latch: Arc<PrewarmLatch>, feed: Box<dyn PrewarmFeed>) -> Self {
        Self {
            latch,
            feed,
            wait_max: COMMIT_WAIT_MAX,
        }
    }

    /// A pre-warm whose hook never runs (`testing`): every frame armed is
    /// started unwarmed, as a hook that never warms would leave it. The
    /// headless loop's forced-miss control: it reads the pacer's gate with
    /// no window and no GPU.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn never_warming() -> Self {
        struct Always;
        impl PrewarmFeed for Always {
            fn fill(&mut self) -> bool {
                true
            }
            fn counts(&self) -> PrewarmCounts {
                PrewarmCounts::default()
            }
            #[cfg(feature = "metrics")]
            fn set_forced_miss(&self, _warm_one_in: u64) {}
        }
        Self::new(Arc::new(PrewarmLatch::new()), Box::new(Always))
    }

    /// The latch.
    #[must_use]
    pub fn latch(&self) -> &PrewarmLatch {
        &self.latch
    }

    /// The latch, to hand another thread (tests).
    #[cfg(test)]
    pub(crate) fn shared_latch(&self) -> Arc<PrewarmLatch> {
        Arc::clone(&self.latch)
    }

    /// Wait up to `wait_max` for a commit under way rather than
    /// [`COMMIT_WAIT_MAX`] (tests, so a commit ended by another thread is
    /// waited for on a loaded machine).
    #[cfg(test)]
    pub(crate) const fn set_wait_max(&mut self, wait_max: Duration) {
        self.wait_max = wait_max;
    }

    /// See [`PrewarmLatch::wait_committed`], at most [`COMMIT_WAIT_MAX`].
    #[must_use]
    pub fn wait_committed(&self, frame: u64) -> Option<bool> {
        self.latch.wait_committed(frame, self.wait_max)
    }

    /// See [`PrewarmFeed::fill`].
    pub fn fill(&mut self) -> bool {
        self.feed.fill()
    }

    /// See [`PrewarmFeed::counts`].
    #[must_use]
    pub fn counts(&self) -> PrewarmCounts {
        self.feed.counts()
    }

    /// A measurement arm (F-841 P2's forced-miss control): the hook
    /// commits only for frames whose number `warm_one_in` divides, and
    /// misses the rest ([`Unwarmed::Forced`]); 0 turns it off. A miss on
    /// every armed frame of a steady stream does not trip the pacer's gate:
    /// a run of unwarmed frames is planned again once, at its first frame.
    /// Mostly missed (31 frames in 32) it trips within about a second (lane
    /// P's simulation).
    #[cfg(feature = "metrics")]
    pub fn set_forced_miss(&self, warm_one_in: u64) {
        self.feed.set_forced_miss(warm_one_in);
    }
}

#[cfg(target_os = "macos")]
pub use metal::{
    FinishedPrewarm, PrewarmBuffer, PrewarmEncoder, PrewarmHook, PrewarmSlot, metal_prewarm,
};

#[cfg(target_os = "macos")]
mod metal {
    use std::time::Duration;

    use kui_frame::vsync::macos::host_time::secs_to_host_ns;
    use objc2_06::Message;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::ProtocolObject;
    use objc2_foundation_03::NSRange;
    use objc2_metal_03::{
        MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus,
        MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLResourceOptions,
    };

    use std::sync::Arc;
    #[cfg(feature = "metrics")]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(feature = "metrics")]
    use std::time::Instant;

    use kui_frame::link_thread::{FrameStartHook, PREWARM_MIN_LEAD};
    use parking_lot::Mutex;

    use super::{PrewarmCounts, PrewarmFeed, PrewarmLatch, PrewarmWork, Unwarmed, WindowPrewarm};

    type CommandBuffer = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

    /// The encoder's own buffer, bytes.
    const WORD: usize = 4;

    /// Whether `buffer` is done on the GPU, completed or errored.
    fn finished(buffer: &ProtocolObject<dyn MTLCommandBuffer>) -> bool {
        let status = buffer.status();
        status == MTLCommandBufferStatus::Completed || status == MTLCommandBufferStatus::Error
    }

    /// A pre-warm command buffer, encoded and never yet committed. Dropping
    /// it releases a Metal buffer on the dropping thread.
    #[must_use = "a pre-warm buffer is committed, or handed back and kept"]
    pub struct PrewarmBuffer {
        buffer: CommandBuffer,
        /// The byte its fill writes (0 for an empty one).
        #[cfg(test)]
        value: u8,
    }

    // SAFETY: an encoded, uncommitted Metal command buffer may be committed
    // or released on any thread: wgpu-hal asserts the same for its own
    // (`wgpu-hal-31.0.1/src/metal/mod.rs:1466`, `unsafe impl Send for
    // CommandBuffer`; its `CommandEncoder`, which holds an uncommitted one,
    // is `Send` too, `:1452`). Nothing encodes into it after
    // `PrewarmEncoder::encode` returns it.
    // The allow: `Retained<ProtocolObject<dyn MTLCommandBuffer>>` is not
    // `Send`, so clippy's denied nursery lint fires, as on
    // `GpuCompletion`'s `Send` impl.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmBuffer {}

    impl PrewarmBuffer {
        /// The byte its fill writes into the encoder's buffer.
        #[cfg(test)]
        pub(crate) const fn value(&self) -> u8 {
            self.value
        }

        /// Its Metal status (tests).
        #[cfg(test)]
        pub(crate) fn status(&self) -> MTLCommandBufferStatus {
            self.buffer.status()
        }
    }

    /// The frame thread's half: it encodes pre-warm buffers on wgpu's own
    /// Metal queue.
    pub struct PrewarmEncoder {
        queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        /// The 4 bytes every fill writes: private to the GPU, as P1
        /// measured, and touched by nothing else, so hazard tracking orders
        /// no frame's work behind a pre-warm.
        word: Retained<ProtocolObject<dyn MTLBuffer>>,
        work: PrewarmWork,
        /// The byte the last fill wrote.
        value: u8,
    }

    // SAFETY: the encoder holds a retained Metal queue (`Send + Sync` in
    // objc2-metal) and its own private 4-byte buffer, which objc2-metal
    // does not mark `Send` (`MTLBuffer` and `MTLResource` add no bound to
    // `NSObjectProtocol`). A Metal buffer may be retained, released and
    // encoded against on any thread, as wgpu-hal asserts for its own
    // (`unsafe impl Send for Buffer`, wgpu-hal-31.0.1
    // `src/metal/mod.rs:896`). One thread at a time encodes with it
    // (`encode` takes `&mut self`); no CPU access touches the buffer.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmEncoder {}

    impl PrewarmEncoder {
        /// An encoder of `work` on `queue`, wgpu's own Metal queue (the one
        /// the frame's buffers and the GPU-completion ring's use), with its
        /// 4-byte buffer made here, once. `None` when the queue is not Metal
        /// or Metal makes no buffer.
        #[must_use]
        pub fn new(queue: &wgpu::Queue, work: PrewarmWork) -> Option<Self> {
            // SAFETY: `as_hal` asks that the raw queue is not destroyed. The
            // encoder only retains it (one more reference, independent of the
            // guard), never destroys it, and only creates command buffers on
            // it.
            let queue = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
                .map(|hal| hal.as_raw().retain())?;
            Self::on(queue, work)
        }

        fn on(
            queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
            work: PrewarmWork,
        ) -> Option<Self> {
            // Its contents start undefined; only fills write them, and
            // nothing reads them but the tests' copy.
            let target = queue.device().newBufferWithLength_options(
                WORD,
                MTLResourceOptions::StorageModePrivate
                    | MTLResourceOptions::HazardTrackingModeTracked,
            )?;
            Some(Self {
                queue,
                word: target,
                work,
                value: 0,
            })
        }

        /// What its buffers carry.
        #[must_use]
        pub const fn work(&self) -> PrewarmWork {
            self.work
        }

        /// The next pre-warm buffer, encoded and not committed. `None` when
        /// Metal gives no buffer or no blit encoder; an encoder-less buffer
        /// is then dropped uncommitted, which Metal allows.
        pub fn encode(&mut self) -> Option<PrewarmBuffer> {
            let value = match self.work {
                PrewarmWork::Fill => self.value.wrapping_add(1).max(1),
                PrewarmWork::Empty => 0,
            };
            let buffer = autoreleasepool(|_| {
                let buffer = self.queue.commandBuffer()?;
                if self.work == PrewarmWork::Fill {
                    let blit = buffer.blitCommandEncoder()?;
                    blit.fillBuffer_range_value(&self.word, NSRange::new(0, WORD), value);
                    blit.endEncoding();
                }
                Some(buffer)
            })?;
            self.value = value;
            Some(PrewarmBuffer {
                buffer,
                #[cfg(test)]
                value,
            })
        }

        /// The 4 bytes of its buffer, copied out by a blit committed after
        /// every pre-warm before it and waited on (tests).
        #[cfg(test)]
        pub(crate) fn word(&self) -> [u8; WORD] {
            autoreleasepool(|_| {
                let readback = self
                    .queue
                    .device()
                    .newBufferWithLength_options(WORD, MTLResourceOptions::StorageModeShared)
                    .expect("a readback buffer");
                let buffer = self.queue.commandBuffer().expect("a command buffer");
                let blit = buffer.blitCommandEncoder().expect("a blit encoder");
                // SAFETY: both buffers hold `WORD` bytes; the copy stays
                // inside them.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                        &self.word, 0, &readback, 0, WORD,
                    );
                }
                blit.endEncoding();
                buffer.commit();
                buffer.waitUntilCompleted();
                // SAFETY: a shared buffer of `WORD` bytes (a `u32`; Metal's
                // contents are page-aligned), written by the copy, which has
                // completed.
                unsafe { readback.contents().cast::<u32>().read_volatile() }.to_ne_bytes()
            })
        }

        /// Fill its buffer with `byte` and wait for the fill (tests): an
        /// empty encoder's buffer then holds a byte its own work never
        /// writes.
        #[cfg(test)]
        pub(crate) fn set_word(&self, byte: u8) {
            autoreleasepool(|_| {
                let buffer = self.queue.commandBuffer().expect("a command buffer");
                let blit = buffer.blitCommandEncoder().expect("a blit encoder");
                blit.fillBuffer_range_value(&self.word, NSRange::new(0, WORD), byte);
                blit.endEncoding();
                buffer.commit();
                buffer.waitUntilCompleted();
            });
        }
    }

    /// A pre-warm the GPU has finished, taken out of the slot.
    ///
    /// Reading its GPU span and releasing it (Metal's dealloc) happen where
    /// the caller takes it, off the committing thread. Dropping it unread
    /// releases it on the dropping thread, uncounted.
    #[must_use = "a finished pre-warm is read where it belongs (`FinishedPrewarm::read`)"]
    pub struct FinishedPrewarm(CommandBuffer);

    // SAFETY: a finished Metal command buffer may be queried and released
    // on any thread (wgpu-hal, as for `PrewarmBuffer`); the slot handed it
    // out and keeps no reference.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for FinishedPrewarm {}

    impl FinishedPrewarm {
        /// Count its GPU span into `counts`, or count it unread (an error,
        /// or no stamp), and release it.
        pub fn read(self, counts: &mut PrewarmCounts) {
            let buffer = self.0;
            if buffer.status() == MTLCommandBufferStatus::Completed {
                // 0 means the stamp has not reached the CPU yet; `status`
                // says it has, so a 0 is counted unread, not waited on.
                let start = secs_to_host_ns(buffer.GPUStartTime());
                let end = secs_to_host_ns(buffer.GPUEndTime());
                if start != 0 && end >= start {
                    counts.note_span(Duration::from_nanos(end - start));
                    return;
                }
            }
            counts.unread += 1;
        }
    }

    /// The committing thread's half: one pre-warm on the GPU at most.
    #[derive(Default)]
    pub struct PrewarmSlot {
        /// The last committed buffer, until it is taken out finished.
        last: Option<CommandBuffer>,
        counts: PrewarmCounts,
    }

    // SAFETY: the slot owns at most one committed Metal command buffer,
    // whose `status` it reads, and which it hands out or releases. Metal
    // command buffers may be queried and released on any thread (wgpu-hal,
    // as for `PrewarmBuffer`).
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmSlot {}

    impl PrewarmSlot {
        /// An empty slot.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Commit `buffer`, unless the last pre-warm is unfinished. Only the
        /// last one's status is read: when it has finished it comes back
        /// out, for the caller to read and release
        /// ([`FinishedPrewarm::read`]). No clock is read; the caller has
        /// the time. What it returns is the caller's to move off the
        /// committing thread: dropping it there releases a Metal buffer
        /// there.
        ///
        /// # Errors
        ///
        /// `buffer` itself, uncommitted, when the last pre-warm is still on
        /// the GPU (the cap), counted in [`PrewarmCounts::capped`].
        pub fn commit(
            &mut self,
            buffer: PrewarmBuffer,
        ) -> Result<Option<FinishedPrewarm>, PrewarmBuffer> {
            if self.last.as_deref().is_some_and(|last| !finished(last)) {
                self.counts.capped += 1;
                return Err(buffer);
            }
            let done = self.last.take().map(FinishedPrewarm);
            autoreleasepool(|_| buffer.buffer.commit());
            self.last = Some(buffer.buffer);
            self.counts.committed += 1;
            Ok(done)
        }

        /// The last pre-warm, once it has finished, for the caller to read
        /// and release; `None` while it runs or when the slot is empty.
        #[must_use = "a finished pre-warm is read where it belongs (`FinishedPrewarm::read`)"]
        pub fn take_finished(&mut self) -> Option<FinishedPrewarm> {
            if self.last.as_deref().is_some_and(finished) {
                self.last.take().map(FinishedPrewarm)
            } else {
                None
            }
        }

        /// Whether a pre-warm is still on the GPU.
        #[must_use]
        pub fn busy(&self) -> bool {
            self.last.as_deref().is_some_and(|last| !finished(last))
        }

        /// What it counted so far: its commits, capped frames and causes.
        #[must_use]
        pub const fn counts(&self) -> PrewarmCounts {
            self.counts
        }

        /// Count a planned frame that went without a pre-warm, for a cause
        /// the committing thread knows.
        pub const fn note_unwarmed(&mut self, cause: Unwarmed) {
            self.counts.unwarmed.note(cause);
        }

        /// Count a hook that claimed a frame, `took` from its call to its
        /// commit's end.
        #[cfg(feature = "metrics")]
        pub fn note_hook(&mut self, took: Duration) {
            let took_ns = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
            self.counts.hooks += 1;
            self.counts.hook_total_ns = self.counts.hook_total_ns.saturating_add(took_ns);
            self.counts.hook_max_ns = self.counts.hook_max_ns.max(took_ns);
        }
    }

    /// What the hook and the feed pass each other: the buffer for the next
    /// commit, the slot, and the last finished pre-warm. Behind a lock that
    /// the latch keeps uncontended: the feed fills it before the loop arms
    /// a frame (at a frame's end, a start planned again, or an idle park),
    /// and the hook commits
    /// only a frame it claimed, which a frame waits for before its first
    /// submit; a hook running for a frame the loop has left fails its
    /// claim before it locks.
    #[derive(Default)]
    struct Cell {
        buffer: Option<PrewarmBuffer>,
        slot: PrewarmSlot,
        /// Finished pre-warms the feed has not read. Every arming fills
        /// first, so one commit at most comes between two fills; the
        /// second place spares the link thread a release should a commit
        /// ever find the first taken.
        finished: [Option<FinishedPrewarm>; 2],
    }

    /// The link thread's half (F-841 D2, D8): a window's frame-start hook,
    /// registered with
    /// [`kui_frame::link_thread::LinkThread::register_with_hook`].
    pub struct PrewarmHook {
        latch: Arc<PrewarmLatch>,
        cell: Mutex<Cell>,
        /// [`WindowPrewarm::set_forced_miss`]'s `warm_one_in`.
        #[cfg(feature = "metrics")]
        forced_miss: AtomicU64,
    }

    impl FrameStartHook for PrewarmHook {
        /// Claims armed `frame` and commits its buffer, `lead_ns` before its
        /// start; nearer than [`PREWARM_MIN_LEAD`] or past it, the frame
        /// goes without one and the cause is counted.
        fn before_start(&self, frame: u64, lead_ns: i64) {
            #[cfg(feature = "metrics")]
            {
                let warm_one_in = self.forced_miss.load(Ordering::Relaxed);
                if warm_one_in != 0 && !frame.is_multiple_of(warm_one_in) {
                    self.miss(frame, Unwarmed::Forced);
                    return;
                }
            }
            if lead_ns <= 0 {
                self.miss(frame, Unwarmed::PastStart);
                return;
            }
            if Duration::from_nanos(lead_ns.unsigned_abs()) < PREWARM_MIN_LEAD {
                self.miss(frame, Unwarmed::ShortLead);
                return;
            }
            #[cfg(feature = "metrics")]
            let called = Instant::now();
            if !self.latch.claim(frame) {
                return;
            }
            // Released cold if the commit unwinds, so the frame's wait ends.
            let mut release = Release {
                latch: &self.latch,
                frame,
                warm: false,
            };
            let mut cell = self.cell.lock();
            let cell = &mut *cell;
            release.warm = match cell.buffer.take() {
                None => {
                    cell.slot.note_unwarmed(Unwarmed::NoBuffer);
                    false
                }
                Some(buffer) => match cell.slot.commit(buffer) {
                    Ok(finished) => {
                        // Kept for the feed, which releases it off this
                        // thread; were both places taken, it goes here.
                        if let Some(free) = cell.finished.iter_mut().find(|kept| kept.is_none()) {
                            *free = finished;
                        }
                        true
                    }
                    // The cap: the last pre-warm is still on the GPU, so
                    // the GPU is awake; the buffer waits for the next frame.
                    Err(buffer) => {
                        cell.buffer = Some(buffer);
                        true
                    }
                },
            };
            #[cfg(feature = "metrics")]
            cell.slot.note_hook(called.elapsed());
        }
    }

    /// A claimed frame's release, on every way out of the hook, unwinding
    /// included.
    struct Release<'a> {
        latch: &'a PrewarmLatch,
        frame: u64,
        warm: bool,
    }

    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.latch.release(self.frame, self.warm);
        }
    }

    impl PrewarmHook {
        /// Armed `frame` goes without a commit, for `cause`, counted once.
        fn miss(&self, frame: u64, cause: Unwarmed) {
            if self.latch.miss(frame) {
                self.cell.lock().slot.note_unwarmed(cause);
            }
        }
    }

    /// The frame thread's half: it encodes the hook's next buffer.
    struct PrewarmFeeder {
        hook: Arc<PrewarmHook>,
        encoder: PrewarmEncoder,
        /// The finished pre-warms it read (`metrics`): spans and unread
        /// ones.
        counts: PrewarmCounts,
    }

    impl PrewarmFeed for PrewarmFeeder {
        /// A frame that gave up on a commit that does not end
        /// ([`super::COMMIT_WAIT_MAX`]) comes here at its end with the hook
        /// still holding the cell: a blocking lock would then hold the
        /// frame thread for as long as that commit, so a held cell is no
        /// buffer (F-883). Otherwise the hook holds it only to count a
        /// miss: the buffer it did not take is still there, and a frame
        /// armed again after one is armed whatever this says.
        fn fill(&mut self) -> bool {
            let (finished, ready) = {
                let Some(mut cell) = self.hook.cell.try_lock() else {
                    return false;
                };
                let cell = &mut *cell;
                let [first, second] = &mut cell.finished;
                let first = first.take().or_else(|| cell.slot.take_finished());
                ([first, second.take()], cell.buffer.is_some())
            };
            // Released here, off the link thread and the lock; their spans
            // are read only with `metrics` (F-841 P3).
            for finished in finished.into_iter().flatten() {
                #[cfg(feature = "metrics")]
                finished.read(&mut self.counts);
                #[cfg(not(feature = "metrics"))]
                drop(finished);
            }
            if ready {
                return true;
            }
            // Encoded outside the lock, which the hook takes to commit.
            let Some(buffer) = self.encoder.encode() else {
                return false;
            };
            let Some(mut cell) = self.hook.cell.try_lock() else {
                return false;
            };
            cell.buffer.get_or_insert(buffer);
            true
        }

        fn counts(&self) -> PrewarmCounts {
            self.counts + self.hook.cell.lock().slot.counts()
        }

        #[cfg(feature = "metrics")]
        fn set_forced_miss(&self, warm_one_in: u64) {
            self.hook.forced_miss.store(warm_one_in, Ordering::Relaxed);
        }
    }

    /// A window's pre-warm on wgpu's own Metal `queue` (F-841).
    ///
    /// The loop's side, and the hook to register on the window's link.
    /// `None` where the queue is not Metal or Metal makes no buffer: the
    /// window then runs with none.
    #[must_use]
    pub fn metal_prewarm(
        queue: &wgpu::Queue,
        work: PrewarmWork,
    ) -> Option<(WindowPrewarm, Arc<PrewarmHook>)> {
        let encoder = PrewarmEncoder::new(queue, work)?;
        let latch = Arc::new(PrewarmLatch::new());
        let hook = Arc::new(PrewarmHook {
            latch: Arc::clone(&latch),
            cell: Mutex::new(Cell::default()),
            #[cfg(feature = "metrics")]
            forced_miss: AtomicU64::new(0),
        });
        let feeder = PrewarmFeeder {
            hook: Arc::clone(&hook),
            encoder,
            counts: PrewarmCounts::default(),
        };
        Some((WindowPrewarm::new(latch, Box::new(feeder)), hook))
    }

    #[cfg(test)]
    mod tests {
        use kui_frame::vsync::macos::host_time::host_now_ns;
        use objc2_06::Message;
        use objc2_06::rc::Retained;
        use objc2_06::runtime::ProtocolObject;
        use objc2_metal_03::{MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue};

        use super::super::{PrewarmCounts, PrewarmWork};
        use super::{FinishedPrewarm, PrewarmBuffer, PrewarmEncoder, PrewarmSlot};
        use crate::graphics::METAL_DEVICE;
        use crate::graphics::gpu_completion::tests::{metal_device, skip_without_metal};
        use crate::graphics::gpu_wait;

        /// wgpu's Metal device and queue; `None` only where the Metal tests
        /// are asked to skip.
        fn metal() -> Option<(wgpu::Device, wgpu::Queue)> {
            match metal_device() {
                Ok(pair) => Some(pair),
                Err(reason) => {
                    skip_without_metal(&reason);
                    None
                }
            }
        }

        /// A command buffer enqueued and not committed: Metal schedules
        /// nothing committed after it on its queue until it is committed,
        /// which dropping it does, so a failing test leaves the queue
        /// running.
        struct Hold(Retained<ProtocolObject<dyn MTLCommandBuffer>>);

        impl Hold {
            fn on(queue: &wgpu::Queue) -> Self {
                // SAFETY: only retained, to enqueue a hold; never destroyed.
                let raw = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
                    .map(|hal| hal.as_raw().retain())
                    .expect("a Metal queue");
                let buffer = raw.commandBuffer().expect("a buffer");
                buffer.enqueue();
                Self(buffer)
            }
        }

        impl Drop for Hold {
            fn drop(&mut self) {
                self.0.commit();
            }
        }

        /// The encoder, a buffer, a finished pre-warm and the slot each move
        /// to the thread that uses them (a compile check).
        #[test]
        fn the_halves_move_between_threads() {
            fn send<T: Send>() {}
            send::<PrewarmEncoder>();
            send::<PrewarmBuffer>();
            send::<FinishedPrewarm>();
            send::<PrewarmSlot>();
        }

        /// Wait until the slot's last pre-warm has finished.
        fn wait_idle(slot: &PrewarmSlot) {
            gpu_wait::until("the pre-warm completes", || !slot.busy());
        }

        /// The hook (F-841 D2, D8): nearer its start than the least lead, or
        /// at or past it, an armed frame goes without a commit, counted once
        /// by cause, and reads unwarmed; within its leads it is claimed and
        /// committed, and starts warmed. A frame it missed, or one not
        /// armed, is left alone. With `metrics`, a forced miss misses the
        /// frames the share leaves out.
        #[test]
        fn the_hook_commits_an_armed_frame_within_its_leads_only() {
            use kui_frame::Warmth;
            use kui_frame::link_thread::{FrameStartHook, PREWARM_MIN_LEAD};

            use super::super::{Started, Unwarmed};

            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let (mut prewarm, hook) =
                super::metal_prewarm(&queue, PrewarmWork::Fill).expect("a pre-warm");
            let least = i64::try_from(PREWARM_MIN_LEAD.as_nanos()).expect("a short lead");
            let within = least * 4;
            let latch = prewarm.shared_latch();
            assert!(prewarm.fill(), "a buffer");
            latch.arm(1);
            hook.before_start(1, least - 1);
            hook.before_start(1, within);
            assert_eq!(latch.warmth(1), Warmth::Unwarmed, "missed, and left so");
            latch.arm(2);
            hook.before_start(2, 0);
            hook.before_start(3, within);
            let counts = prewarm.counts();
            assert_eq!(
                (
                    counts.unwarmed.get(Unwarmed::ShortLead),
                    counts.unwarmed.get(Unwarmed::PastStart),
                    counts.committed
                ),
                (1, 1, 0),
                "{counts:?}"
            );
            latch.arm(3);
            hook.before_start(3, within);
            assert_eq!(latch.start(3), Started::Warmed);
            assert_eq!(prewarm.counts().committed, 1);
            assert!(prewarm.fill(), "a new buffer after the commit");
            gpu_wait::until("the pre-warm completes", || !hook.cell.lock().slot.busy());
            #[cfg(feature = "metrics")]
            {
                prewarm.set_forced_miss(2);
                latch.arm(5);
                hook.before_start(5, within);
                assert_eq!(latch.warmth(5), Warmth::Unwarmed, "forced");
                latch.arm(6);
                hook.before_start(6, within);
                assert_eq!(latch.warmth(6), Warmth::Warm, "the share's frame");
                let counts = prewarm.counts();
                assert_eq!(
                    (counts.unwarmed.get(Unwarmed::Forced), counts.committed),
                    (1, 2),
                    "{counts:?}"
                );
            }
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// F-883: a fill never waits for the hook. While the hook holds the
        /// cell (a commit that does not end, which the frame gave up on), it
        /// says there is no buffer; the cell free again, it makes one.
        #[test]
        fn a_fill_does_not_wait_for_a_hook_that_does_not_return() {
            use std::sync::mpsc;
            use std::time::Duration;

            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((_device, queue)) = metal() else {
                return;
            };
            let (mut prewarm, hook) =
                super::metal_prewarm(&queue, PrewarmWork::Fill).expect("a pre-warm");
            let held = hook.cell.lock();
            let (filled, told) = mpsc::channel();
            let frame = std::thread::spawn(move || {
                let _ = filled.send(prewarm.fill());
                prewarm
            });
            let told = told.recv_timeout(Duration::from_secs(10));
            // Freed first, so a fill that waited ends.
            drop(held);
            let mut prewarm = frame.join().expect("the frame thread");
            assert_eq!(told, Ok(false), "no buffer, and no wait");
            assert!(prewarm.fill(), "the cell free again");
            assert!(hook.cell.lock().buffer.is_some());
        }

        /// A fill pre-warm is encoded and left uncommitted, then committed
        /// by the slot, which hands the one before it back out once
        /// finished: each writes its byte into the encoder's buffer, and
        /// each one's GPU span is read, inside the time from its commit to
        /// its finish. How long a span is depends on the GPU's other work
        /// (another process's, or a device's first fill: 75 ms read once),
        /// so its price is read in a quiet window (F-841 P3), not here. A
        /// buffer that errors or completes with no stamp (counted unread)
        /// is not made here.
        #[test]
        fn a_committed_fill_writes_its_byte_and_its_span_is_read() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut encoder = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            let mut slot = PrewarmSlot::new();
            let mut read = PrewarmCounts::default();
            let mut lived = 0;
            for round in 1..=3_u8 {
                let buffer = encoder.encode().expect("a buffer");
                assert_eq!(buffer.value(), round, "each fill writes a new byte");
                assert_eq!(
                    buffer.status(),
                    MTLCommandBufferStatus::NotEnqueued,
                    "encoding commits nothing"
                );
                let before = host_now_ns();
                let done = slot.commit(buffer).unwrap_or_else(|_| panic!("committed"));
                assert_eq!(done.is_some(), round > 1, "the one before comes back out");
                if let Some(done) = done {
                    done.read(&mut read);
                }
                wait_idle(&slot);
                lived += host_now_ns() - before;
                assert_eq!(encoder.word(), [round; 4], "the fill landed");
            }
            slot.take_finished()
                .expect("the last, finished")
                .read(&mut read);
            assert!(slot.take_finished().is_none(), "taken once");
            let (committed, counts) = (slot.counts(), read);
            assert_eq!((committed.committed, committed.capped), (3, 0));
            assert_eq!((counts.spans, counts.unread), (3, 0));
            assert!(
                counts.span_max_ns > 0 && counts.span_total_ns <= lived,
                "spans read, each inside its buffer's life ({lived} ns): {counts:?}"
            );
            assert_eq!((committed + counts).unwarmed.total(), 0);
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// The cap: while the last pre-warm is still on the GPU (held behind
        /// an enqueued, uncommitted buffer), the next is handed back
        /// uncommitted and counted capped, not unwarmed; once the last
        /// finishes, it commits and the last comes back out.
        #[test]
        fn a_pre_warm_waits_for_the_last_one_to_leave_the_gpu() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut encoder = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            let mut slot = PrewarmSlot::new();
            let hold = Hold::on(&queue);
            let first = encoder.encode().expect("a buffer");
            assert!(
                slot.commit(first).is_ok_and(|done| done.is_none()),
                "the first commits"
            );
            assert!(slot.busy() && slot.take_finished().is_none(), "held");
            let second = encoder.encode().expect("a buffer");
            let second = slot
                .commit(second)
                .err()
                .expect("the first is still on the GPU");
            assert_eq!(
                second.status(),
                MTLCommandBufferStatus::NotEnqueued,
                "handed back uncommitted"
            );
            let counts = slot.counts();
            assert_eq!((counts.committed, counts.capped), (1, 1));
            assert_eq!(counts.unwarmed.total(), 0, "a capped frame is not unwarmed");
            drop(hold);
            wait_idle(&slot);
            let done = slot
                .commit(second)
                .ok()
                .flatten()
                .expect("committed once the first left, which comes back out");
            let mut read = PrewarmCounts::default();
            done.read(&mut read);
            wait_idle(&slot);
            slot.take_finished().expect("finished").read(&mut read);
            assert_eq!((slot.counts().committed, read.spans), (2, 2));
            assert_eq!(encoder.word(), [2; 4], "the second's fill landed last");
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// An empty pre-warm carries no work and commits like a fill (its
        /// buffer keeps a byte set before); an encoded buffer dropped
        /// uncommitted never runs, and leaves the queue running.
        #[test]
        fn an_empty_or_dropped_pre_warm_leaves_the_queue_running() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut empty = PrewarmEncoder::new(&queue, PrewarmWork::Empty).expect("an encoder");
            let mut slot = PrewarmSlot::new();
            let mut read = PrewarmCounts::default();
            empty.set_word(7);
            let buffer = empty.encode().expect("a buffer");
            assert_eq!(buffer.value(), 0);
            assert!(slot.commit(buffer).is_ok());
            wait_idle(&slot);
            assert_eq!(empty.word(), [7; 4], "an empty pre-warm writes nothing");
            let mut fill = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            let first = fill.encode().expect("a buffer");
            if let Some(done) = slot.commit(first).ok().flatten() {
                done.read(&mut read);
            }
            wait_idle(&slot);
            assert_eq!(fill.word(), [1; 4], "the first fill landed");
            drop(fill.encode().expect("a buffer"));
            assert_eq!(fill.word(), [1; 4], "the dropped fill never ran");
            let after = fill.encode().expect("a buffer");
            if let Some(done) = slot.commit(after).ok().flatten() {
                done.read(&mut read);
            }
            wait_idle(&slot);
            assert_eq!(fill.word(), [3; 4], "the queue ran on");
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// A steady pre-warm (encode, commit, then the finished one read and
        /// released) allocates nothing of KUI's once warm, for either work:
        /// Metal allocates each buffer, KUI nothing. Each phase is counted
        /// on its own; the wait between is not. A debug build's fill is the
        /// one exception, and not KUI's: objc2 checks each message's
        /// argument types against the runtime's, and parses a struct
        /// argument's (the fill's `NSRange`) into a name and a field list,
        /// 2 allocations a fill. A release build checks nothing (0 in every
        /// phase, read once).
        #[test]
        fn a_steady_pre_warm_allocates_nothing() {
            fn counted<R>(run: impl FnOnce() -> R) -> (R, usize) {
                let before = crate::alloc_counter::thread_snapshot();
                let out = run();
                let allocs = crate::alloc_counter::thread_snapshot()
                    .delta_since(before)
                    .allocs;
                (out, allocs)
            }
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut read = Vec::new();
            for work in [PrewarmWork::Fill, PrewarmWork::Empty] {
                let mut encoder = PrewarmEncoder::new(&queue, work).expect("an encoder");
                let mut slot = PrewarmSlot::new();
                let mut counts = PrewarmCounts::default();
                let mut phases = [[0; 3]; 9];
                for round in &mut phases {
                    let (buffer, in_encode) = counted(|| encoder.encode());
                    let buffer = buffer.expect("a buffer");
                    let (committed, in_commit) = counted(|| slot.commit(buffer).is_ok());
                    assert!(committed);
                    wait_idle(&slot);
                    let ((), in_read) = counted(|| {
                        slot.take_finished().expect("finished").read(&mut counts);
                    });
                    *round = [in_encode, in_commit, in_read];
                }
                read.push((work, phases));
            }
            gpu_wait::device_idle(&device, "the pre-warms complete");
            let fill_check = if cfg!(debug_assertions) { 2 } else { 0 };
            let steady = |work| match work {
                PrewarmWork::Fill => [fill_check, 0, 0],
                PrewarmWork::Empty => [0; 3],
            };
            assert!(
                read.iter()
                    .all(|(work, phases)| phases[1..].iter().all(|round| *round == steady(*work))),
                "allocations a round (encode, commit, read), past the first: {read:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    use kui_frame::Warmth;

    use super::{COMMIT_WAIT_MAX, PrewarmCounts, PrewarmLatch, Started, Unwarmed, UnwarmedCounts};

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

    /// Each cause counts in its own place, in [`Unwarmed::ALL`]'s order.
    #[test]
    fn each_cause_counts_in_its_own_place() {
        let mut counts = UnwarmedCounts::default();
        for (place, cause) in Unwarmed::ALL.into_iter().enumerate() {
            assert_eq!(cause.index(), place, "{cause:?}");
            for _ in 0..=place {
                counts.note(cause);
            }
        }
        for (place, cause) in Unwarmed::ALL.into_iter().enumerate() {
            assert_eq!(counts.get(cause), place as u64 + 1, "{cause:?}");
        }
        assert_eq!(counts.total(), 1 + 2 + 3 + 4 + 5 + 6);
    }

    /// Two threads' counts add: sums, and the longer longest span.
    #[test]
    fn two_threads_counts_add() {
        let mut hook = PrewarmCounts {
            committed: 7,
            capped: 2,
            ..PrewarmCounts::default()
        };
        hook.unwarmed.note(Unwarmed::ShortLead);
        let mut frame = PrewarmCounts {
            unread: 1,
            start_waits: 3,
            ..PrewarmCounts::default()
        };
        frame.note_span(std::time::Duration::from_micros(9));
        frame.note_span(std::time::Duration::from_micros(4));
        frame.unwarmed.note(Unwarmed::NoMark);
        let both = hook + frame;
        assert_eq!(both, frame + hook, "either way round");
        assert_eq!(
            (both.committed, both.capped, both.unread, both.start_waits),
            (7, 2, 1, 3)
        );
        assert_eq!(
            (both.spans, both.span_total_ns, both.span_max_ns),
            (2, 13_000, 9_000)
        );
        assert_eq!(
            (
                both.unwarmed.get(Unwarmed::ShortLead),
                both.unwarmed.get(Unwarmed::NoMark),
                both.unwarmed.total()
            ),
            (1, 1, 2)
        );
        let twice = frame + frame;
        assert_eq!(
            (twice.spans, twice.span_total_ns, twice.span_max_ns),
            (4, 26_000, 9_000),
            "the longest span is the longer, not their sum"
        );
    }
}
