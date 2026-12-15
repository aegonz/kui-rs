//! loom models of the GPU pre-warm's latch (`src/graphics/prewarm/latch.rs`,
//! F-841 D8, F-877): the link thread takes a marked start and runs its hook
//! while the frame thread plans the frame again, parks, or starts it. loom
//! runs each model under every interleaving up to the preemption bound. Its
//! limits (loom's README): `SeqCst` is treated as `AcqRel`, and load
//! buffering is not explored.
//!
//! The latch, the loop's whole decision on a start and the hook's claim,
//! commit and release are the shipped source. Here are only stand-ins for
//! what they run between: the link's registry (a mark taken under its lock,
//! its hook run after it), the buffer the two threads pass, and the GPU's
//! queue, a cell with no lock, so a commit that overlaps a frame's submit
//! fails the model. The models have no clock: a start is a number of steps,
//! and a pass of the link comes at the step the model gives it.
//!
//! What must hold of every frame: told warm and started warm, its pre-warm
//! was committed for a start less than `KEEP_WARM` before, and no commit for
//! it comes after its submit. A frame whose new start's hook came in time is
//! told warm ([`warm_at_new`]): told unwarmed it would repeat. Each model
//! counts what its executions reached, and fails if it never reached the
//! race it is for.
//!
//! A frame that builds nothing to present is the models' own copy of the
//! loop's (`produce_clean`, `end_frame`): it starts, and waits at its end
//! for a commit under way before the next frame is armed (F-914). That the
//! loop keeps this order is for kui-host's unit tests. Not modelled: a
//! frame end whose wait gives up (the models wait without bound; the hang
//! guard's case), and one whose pre-warm is held off at its end and armed
//! at the next start instead.
//!
//! The crate compiles only under `cfg(loom)`. It includes the shipped
//! source by path, so `cfg(all(test, loom))` holds in it and it takes
//! loom's atomics and `Arc`. From the workspace root:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-host --test loom_prewarm
//! ```

#![cfg(loom)]

// The latch's own source, compiled into this crate against loom.
#[allow(dead_code)]
#[path = "../src/graphics/prewarm/latch.rs"]
mod latch;

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32 as Count, Ordering::Relaxed};
use std::time::{Duration, Instant};

use latch::{KEEP_WARM, PrewarmLatch, StartMark, StartMarks, Started, Told};
use loom::cell::UnsafeCell;
use loom::sync::{Arc, Mutex};
use loom::thread::{self, JoinHandle};

/// One step of a model's time: [`KEEP_WARM`] is `KEEP` of them.
const STEP: Duration = Duration::from_micros(100);
const KEEP: u32 = 6;

/// The first start, and one the keep or more past it.
const OLD: u32 = 10;
const NEW: u32 = OLD + 2 * KEEP;

/// How far ahead of a start the link's pass finds its mark due.
const LEAD: u32 = 1;

/// The start `step`.
fn at(step: u32) -> Instant {
    static BASE: LazyLock<Instant> = LazyLock::new(Instant::now);
    *BASE + STEP * step
}

/// What the executions of one model reached, counted outside loom.
#[derive(Debug, Default)]
struct Seen {
    /// A claim or a miss refused for a ticket the loop had left. Read after
    /// the refusal: a late refusal the loop re-arms past before the read
    /// counts here too, so reaching it says less than it seems.
    stale: Count,
    /// One refused for the loop's ticket: its frame had started or been
    /// taken back, or a hook had come for it.
    late: Count,
    /// A miss that landed.
    missed: Count,
    /// A frame taken back before its hook came.
    disarmed: Count,
    /// A fill refused: the hook held the buffer.
    held: Count,
    /// A plan that found its commit under way, and asked for a wake at the
    /// old start.
    rewake: Count,
    /// Told warm, the commit ended before the decide.
    ended: Count,
    /// Told warm, the commit under way at the decide.
    under_way: Count,
    /// Told that its commit was for a start too long gone.
    gone: Count,
    /// Started with nothing armed for it.
    unarmed: Count,
    /// Told unwarmed.
    unwarmed: Count,
    /// Frames that started mid-commit and waited for its end.
    waited: Count,
    /// Waits that gave up.
    gave_up: Count,
    /// Told warm, the commit under way at the decide, which then did not
    /// warm, or was not waited out.
    cold: Count,
    /// Frames that started mid-commit, built nothing to present, and
    /// waited for the commit at their end.
    clean_waited: Count,
}

fn note(count: &Count) {
    count.fetch_add(1, Relaxed);
}

/// One entry of the GPU's queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    /// A pre-warm, and the start it was committed for.
    Prewarm(Instant),
    Frame,
}

/// What the link thread and the frame thread share.
struct Link {
    latch: Arc<PrewarmLatch>,
    /// The registry's entry: the mark, taken under its lock.
    mark: Mutex<Option<(u64, Instant)>>,
    /// Whether a buffer waits for the hook.
    buffer: Mutex<bool>,
    /// The GPU's queue. loom fails an access that overlaps another.
    queue: UnsafeCell<Vec<Work>>,
    /// The queue's lock, only where a commit may overlap a submit: a frame
    /// whose wait gave up.
    overlaps: Option<Mutex<()>>,
    seen: std::sync::Arc<Seen>,
}

// SAFETY: `queue` is loom's cell: an access that overlaps another fails the
// model.
unsafe impl Sync for Link {}
// SAFETY: as above.
unsafe impl Send for Link {}

impl Link {
    /// One pass of the link thread at `now`: a mark due by then is taken
    /// under the registry's lock and its hook run after it. At or past its
    /// start the hook misses.
    fn pass(&self, now: u32) {
        let due = {
            let mut mark = self.mark.lock().unwrap();
            if mark.is_some_and(|(_, start)| start <= at(now + LEAD)) {
                mark.take()
            } else {
                None
            }
        };
        let Some((ticket, start)) = due else { return };
        let done = if start <= at(now) {
            let missed = self.latch.miss(ticket);
            if missed {
                note(&self.seen.missed);
            }
            missed
        } else {
            self.latch.commit(ticket, || {
                // Held until the commit is done, as the shipped hook does.
                let mut buffer = self.buffer.lock().unwrap();
                let ready = std::mem::take(&mut *buffer);
                if ready {
                    self.submit(Work::Prewarm(start));
                }
                ready
            })
        };
        if !done {
            note(if self.latch.holds(ticket) {
                &self.seen.late
            } else {
                &self.seen.stale
            });
        }
    }

    /// The feed's fill: it never waits for the hook.
    fn fill(&self) -> bool {
        let Ok(mut buffer) = self.buffer.try_lock() else {
            note(&self.seen.held);
            return false;
        };
        *buffer = true;
        true
    }

    /// Put `work` on the queue. The work before it.
    fn submit(&self, work: Work) -> Option<Work> {
        let _lock = self.overlaps.as_ref().map(|lock| lock.lock().unwrap());
        self.queue.with_mut(|queue| {
            // SAFETY: loom checks that no other access overlaps this one.
            let queue = unsafe { &mut *queue };
            let last = queue.last().copied();
            queue.push(work);
            last
        })
    }
}

/// The frame thread: `WindowLoop`'s calls, in its order.
struct Window {
    marks: StartMarks,
    link: Arc<Link>,
    frame: u64,
    /// Whether the pacer wants a pre-warm.
    wanted: bool,
    /// Whether a frame may start with nothing armed for it: the pre-warm
    /// off, or its fill refused.
    may_go_unarmed: bool,
    /// A frame that built nothing to present started mid-commit, and has
    /// not waited for it.
    commit_wait: bool,
}

impl Window {
    /// Frame 1 armed, as at the end of the frame before it, and marked for
    /// [`OLD`].
    fn new(seen: &std::sync::Arc<Seen>, may_overlap: bool) -> Self {
        let latch = Arc::new(PrewarmLatch::default());
        let link = Arc::new(Link {
            latch: Arc::clone(&latch),
            mark: Mutex::new(None),
            buffer: Mutex::new(false),
            queue: UnsafeCell::new(Vec::new()),
            overlaps: may_overlap.then(|| Mutex::new(())),
            seen: std::sync::Arc::clone(seen),
        });
        let mut window = Self {
            marks: StartMarks::new(latch),
            link,
            frame: 0,
            wanted: true,
            may_go_unarmed: false,
            commit_wait: false,
        };
        window.end_frame();
        window.plan(OLD);
        window
    }

    /// The frame's end: a commit a clean frame started under is waited
    /// for (F-914), then the next frame is armed, its buffer filled first.
    fn end_frame(&mut self) {
        if std::mem::take(&mut self.commit_wait) {
            assert!(self.marks.wait_ended(Duration::MAX).is_some());
            note(&self.link.seen.clean_waited);
        }
        self.frame += 1;
        if self.link.fill() {
            self.marks.arm(self.frame);
        }
    }

    /// The pre-warm goes off.
    fn switch_off(&mut self) {
        self.wanted = false;
        if self.marks.disarm() {
            note(&self.link.seen.disarmed);
        }
    }

    /// The next frame starts at `start`, the GPU `busy` with the last one
    /// there or not.
    fn wait_start(&mut self, start: u32, busy: bool) -> StartMark {
        let Self {
            marks,
            link,
            frame,
            wanted,
            ..
        } = self;
        let plan = marks.plan(*frame, at(start), || *wanted, || link.fill(), || busy);
        *link.mark.lock().unwrap() = match plan {
            StartMark::Marked(ticket) => Some((ticket, at(start))),
            StartMark::Plain | StartMark::Kept | StartMark::Rewake(_) => None,
        };
        if matches!(plan, StartMark::Rewake(_)) {
            note(&link.seen.rewake);
        }
        plan
    }

    fn plan(&mut self, start: u32) -> StartMark {
        self.wait_start(start, false)
    }

    /// Something owed comes before the start: armed plain.
    fn owed(&self) {
        *self.link.mark.lock().unwrap() = None;
    }

    /// The loop parks with nothing due.
    fn park(&mut self) {
        self.owed();
        let Self {
            marks,
            link,
            frame,
            wanted,
            ..
        } = self;
        marks.park(*frame, || *wanted, || link.fill());
    }

    /// A frame decided and started at `now` that builds nothing to
    /// present: it submits nothing, and leaves a commit under way to its
    /// end.
    fn produce_clean(&mut self, now: u32) {
        let _ = self.marks.told(at(now));
        self.commit_wait = matches!(self.marks.start(), Started::Committing);
    }

    /// The frame is decided and started at `now`: what must hold of it.
    fn produce(&self, now: u32) -> Told {
        self.produce_waiting(now, Duration::MAX)
    }

    /// [`Self::produce`], a commit under way waited for within `bound`.
    fn produce_waiting(&self, now: u32, bound: Duration) -> Told {
        let seen = &self.link.seen;
        // Read before the decide: a commit that had ended here had ended
        // there too.
        let ended = self.marks.warmed();
        let told = self.marks.told(at(now));
        let warmed = match self.marks.start() {
            Started::Warmed => Some(true),
            Started::Committing => {
                let ended = self.marks.wait_ended(bound);
                note(if ended.is_some() {
                    &seen.waited
                } else {
                    &seen.gave_up
                });
                ended
            }
            Started::Unwarmed { .. } => Some(false),
            Started::NotArmed => {
                assert!(self.may_go_unarmed, "a frame not armed");
                assert_eq!(told, Told::Warm, "nothing armed");
                note(&seen.unarmed);
                self.link.submit(Work::Frame);
                return told;
            }
        };
        let last = self.link.submit(Work::Frame);
        match told {
            Told::Warm if warmed == Some(true) => {
                let Some(Work::Prewarm(start)) = last else {
                    panic!("told warm with nothing committed");
                };
                assert!(
                    at(now) < start + KEEP_WARM,
                    "told warm {:?} after the start it was committed for",
                    at(now) - start
                );
                note(if ended { &seen.ended } else { &seen.under_way });
            }
            // Under way at the decide, and it came to nothing.
            Told::Warm => {
                assert!(!ended, "told warm, its commit ended cold");
                note(&seen.cold);
            }
            Told::Gone => note(&seen.gone),
            Told::Unwarmed => note(&seen.unwarmed),
        }
        told
    }
}

/// `body` beside the link thread's `passes` (the step each comes at), the
/// first frame armed and marked for [`OLD`].
fn beside(
    passes: &'static [u32],
    may_overlap: bool,
    body: impl Fn(&mut Window, JoinHandle<()>) + Send + Sync + 'static,
) -> std::sync::Arc<Seen> {
    assert_eq!(STEP * KEEP, KEEP_WARM, "the models' keep is the latch's");
    let seen = std::sync::Arc::new(Seen::default());
    let counts = std::sync::Arc::clone(&seen);
    loom::model(move || {
        let mut window = Window::new(&counts, may_overlap);
        let link = Arc::clone(&window.link);
        let link = thread::spawn(move || {
            for &now in passes {
                link.pass(now);
            }
        });
        body(&mut window, link);
    });
    println!("{seen:?}");
    seen
}

/// Every count named was reached.
macro_rules! reached {
    ($seen:expr, $($count:ident),+) => {{
        let seen = $seen;
        $(assert!(seen.$count.load(Relaxed) > 0, "never reached: {}", stringify!($count));)+
    }};
}

/// `body` moves the frame to [`NEW`] beside the passes that run [`OLD`]'s
/// hook. The link then has the time to [`NEW`]: the wake at the old start
/// where the loop asked for one (a deadline fires only once the hook has
/// returned), and the new start's own pass. The frame must be told warm.
fn warm_at_new(passes: &'static [u32], body: fn(&mut Window) -> StartMark) -> std::sync::Arc<Seen> {
    beside(passes, false, move |window, link| {
        let plan = body(window);
        link.join().unwrap();
        if let StartMark::Rewake(start) = plan {
            assert_eq!(start, at(OLD), "a wake at the old start");
            let plan = window.plan(NEW);
            assert!(matches!(plan, StartMark::Marked(_)), "{plan:?}");
        }
        window.link.pass(NEW - LEAD);
        assert_eq!(window.produce(NEW), Told::Warm, "a repeat");
    })
}

/// F-877's race: the link takes the old start's mark, the loop plans the
/// frame again for a later one, the hook runs. The frame starts at the new
/// start at any point of it, the new start's own pass included.
#[test]
fn a_start_moves_as_its_hook_runs() {
    let seen = beside(&[OLD - LEAD, NEW - LEAD], false, |window, link| {
        window.plan(NEW);
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(
        seen, stale, late, rewake, ended, under_way, gone, unwarmed, waited
    );
}

/// The same, the link given its time: no repeat.
#[test]
fn a_moved_start_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD], |window| window.plan(NEW));
    reached!(seen, stale, rewake, ended);
}

/// The old hook comes at its start, too late: its miss is not the new
/// start's.
#[test]
fn a_late_hook_misses_only_its_own_start() {
    let seen = warm_at_new(&[OLD], |window| window.plan(NEW));
    reached!(seen, stale, missed, ended);
}

/// A wake from elsewhere plans the new start again while the hook may still
/// be committing.
#[test]
fn a_second_wake_changes_nothing() {
    let seen = warm_at_new(&[OLD - LEAD], |window| {
        window.plan(NEW);
        window.plan(NEW)
    });
    reached!(seen, stale, rewake, ended);
}

/// The start moves into the last frame's busy span, armed plain there, then
/// past it.
#[test]
fn a_start_dropped_for_a_busy_gpu_then_moved_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD], |window| {
        assert_eq!(window.wait_start(OLD + 1, true), StartMark::Plain);
        window.plan(NEW)
    });
    reached!(seen, stale, rewake, ended);
}

/// The window parks with nothing due, then is woken.
#[test]
fn a_start_after_an_idle_park_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD], |window| {
        window.park();
        window.plan(NEW)
    });
    reached!(seen, stale, rewake, ended);
}

/// Something owed comes first and the same start is marked again: two marks,
/// and two hooks, of one ticket.
#[test]
fn a_start_marked_twice_then_moved_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD, OLD - LEAD], |window| {
        window.owed();
        window.plan(OLD);
        window.plan(NEW)
    });
    reached!(seen, stale, late, rewake, ended);
}

/// The start moves twice, two hooks on their way.
#[test]
fn a_start_that_moves_twice_is_warm() {
    const LAST: u32 = NEW + 2 * KEEP;
    let seen = beside(&[OLD - LEAD, NEW - LEAD], false, |window, link| {
        window.plan(NEW);
        let plan = window.plan(LAST);
        link.join().unwrap();
        if matches!(plan, StartMark::Rewake(_)) {
            let plan = window.plan(LAST);
            assert!(matches!(plan, StartMark::Marked(_)), "{plan:?}");
        }
        window.link.pass(LAST - LEAD);
        assert_eq!(window.produce(LAST), Told::Warm, "a repeat");
    });
    reached!(seen, stale, rewake, ended);
}

/// The pre-warm switched off and on again before the frame starts, the old
/// hook on its way.
#[test]
fn a_frame_switched_off_and_on_is_not_the_old_hooks() {
    let seen = beside(&[OLD - LEAD], false, |window, link| {
        window.switch_off();
        window.wanted = true;
        window.plan(NEW);
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(seen, stale, disarmed, unwarmed);
}

/// The start moves by less than the keep: a commit for the old one covers
/// it, and an armed one is the new one's.
#[test]
fn a_start_that_moves_less_than_the_keep_is_covered() {
    const NEAR: u32 = OLD + KEEP - 1;
    let seen = beside(&[OLD - LEAD, NEAR - LEAD], false, |window, link| {
        let plan = window.plan(NEAR);
        assert!(!matches!(plan, StartMark::Rewake(_)), "{plan:?}");
        window.produce(NEAR);
        link.join().unwrap();
    });
    reached!(seen, stale, late, ended, under_way, unwarmed, waited);
}

/// A frame committed for the old start and armed again for the new one
/// starts during the second commit: it waits for that one's end, not the
/// first's.
#[test]
fn a_frame_waits_for_its_second_commit() {
    let seen = beside(&[], false, |window, link| {
        link.join().unwrap();
        window.link.pass(OLD - LEAD);
        window.plan(NEW);
        let link = Arc::clone(&window.link);
        let link = thread::spawn(move || link.pass(NEW - LEAD));
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(seen, late, ended, under_way, unwarmed, waited);
}

/// A frame starts at its start with its hook on its way, and the next is
/// armed and marked: no commit of either overlaps a submit.
#[test]
fn the_next_frame_is_not_the_last_ones_hooks() {
    let seen = beside(&[OLD - LEAD, NEW - LEAD], false, |window, link| {
        window.produce(OLD);
        window.end_frame();
        window.plan(NEW);
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(seen, stale, late, ended, under_way, unwarmed, waited);
}

/// F-914: a frame starts at its start with its hook on its way and builds
/// nothing to present. The next frame, armed at its end and marked for a
/// later start, finds its own buffer: its hook in time, it is told warm.
#[test]
fn a_clean_frame_leaves_the_next_its_buffer() {
    let seen = beside(&[OLD - LEAD], false, |window, link| {
        window.produce_clean(OLD);
        window.end_frame();
        window.plan(NEW);
        link.join().unwrap();
        window.link.pass(NEW - LEAD);
        assert_eq!(window.produce(NEW), Told::Warm, "a repeat");
    });
    reached!(seen, stale, late, clean_waited, ended);
}

/// F-914: the same, the next frame started at its start with the old hook
/// still on its way: no commit for the old start overlaps its submit.
#[test]
fn a_clean_frames_commit_ends_before_the_next_frame() {
    let seen = beside(&[OLD - LEAD], false, |window, link| {
        window.produce_clean(OLD);
        window.end_frame();
        window.plan(NEW);
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(seen, stale, late, clean_waited, unwarmed);
}

/// A hook that finds no buffer: the frame is told so once that commit has
/// ended, and one that started during it finds that it did not warm.
#[test]
fn a_commit_with_no_buffer_ends_cold() {
    let seen = beside(&[], false, |window, link| {
        link.join().unwrap();
        *window.link.buffer.lock().unwrap() = false;
        let link = Arc::clone(&window.link);
        let link = thread::spawn(move || link.pass(OLD - LEAD));
        window.produce(OLD);
        link.join().unwrap();
    });
    reached!(seen, late, unwarmed, waited, cold);
}

/// The pre-warm goes off as the hook runs, and the start moves: the new one
/// is neither marked nor woken for, whatever the hook did, and nothing is
/// committed for it. (A frame the hook claimed before the switch starts
/// mid-commit and waits for it.)
#[test]
fn a_start_that_moves_with_the_prewarm_off_is_not_marked() {
    let seen = beside(&[OLD - LEAD, NEW - LEAD], false, |window, link| {
        window.may_go_unarmed = true;
        window.switch_off();
        let plan = window.plan(NEW);
        assert_eq!(plan, StartMark::Plain);
        window.produce(NEW);
        link.join().unwrap();
        window.link.queue.with(|queue| {
            // SAFETY: loom checks that no write overlaps this read.
            let queue = unsafe { &*queue };
            assert!(!queue.contains(&Work::Prewarm(at(NEW))), "{queue:?}");
        });
    });
    reached!(seen, late, disarmed, gone, unarmed);
}

/// A frame gives up on its commit and the next is armed: the old hook's
/// release, whenever it comes, is not the next frame's. The old hook may
/// take the next frame's buffer, which is then told unwarmed, or hold it at
/// the frame's end, when the next goes unarmed.
#[test]
fn a_release_after_a_wait_that_gave_up_changes_nothing() {
    let seen = beside(&[OLD - LEAD], true, |window, link| {
        window.may_go_unarmed = true;
        window.produce_waiting(OLD, Duration::ZERO);
        window.end_frame();
        window.plan(NEW);
        link.join().unwrap();
        window.link.pass(NEW - LEAD);
        window.produce(NEW);
    });
    reached!(seen, gave_up, held, ended, unwarmed);
}

/// The same, the next frame's decide, start and wait beside the old hook's
/// commit and its own.
#[test]
fn a_frame_after_a_wait_that_gave_up_reads_its_own_hook() {
    let seen = beside(&[OLD - LEAD, NEW - LEAD], true, |window, link| {
        window.may_go_unarmed = true;
        window.produce_waiting(OLD, Duration::ZERO);
        window.end_frame();
        window.plan(NEW);
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(seen, gave_up, held, ended, under_way, unwarmed, unarmed);
}
