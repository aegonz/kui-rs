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
//! What must hold of every frame: told warm, its pre-warm was committed for
//! a start less than `KEEP_WARM` before, or its commit was still under way
//! at the decide and the frame waited for it. A frame whose new start's hook
//! came in time is told warm ([`warm_at_new`]): told unwarmed it would
//! repeat. Each model counts what its executions reached, and fails if it
//! never reached the race it is for.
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
    /// A claim or a miss refused: its ticket was not the word's, or its
    /// frame had started.
    refused: Count,
    /// A plan that found its commit under way, and asked for a wake at the
    /// old start.
    rewake: Count,
    /// Told warm, the commit ended before the decide.
    ended: Count,
    /// Told warm, the commit under way at the decide.
    under_way: Count,
    /// Told that its commit was for a start too long gone.
    gone: Count,
    /// Told unwarmed.
    unwarmed: Count,
    /// Frames that started mid-commit and waited for its end.
    waited: Count,
    /// Waits that gave up.
    gave_up: Count,
    /// Told warm, the commit under way at the decide, which then did not
    /// warm, or was not waited out.
    cold: Count,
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
            self.latch.miss(ticket)
        } else {
            self.latch.commit(ticket, || {
                let ready = std::mem::take(&mut *self.buffer.lock().unwrap());
                if ready {
                    self.submit(Work::Prewarm(start));
                }
                ready
            })
        };
        if !done {
            note(&self.seen.refused);
        }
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
        };
        window.end_frame();
        window.plan(OLD);
        window
    }

    /// The frame's end: the next one is armed, its buffer filled first.
    fn end_frame(&mut self) {
        self.frame += 1;
        *self.link.buffer.lock().unwrap() = true;
        self.marks.arm(self.frame);
    }

    /// The next frame starts at `start`, the GPU `busy` with the last one
    /// there or not.
    fn wait_start(&mut self, start: u32, busy: bool) -> StartMark {
        let Self { marks, link, frame } = self;
        let fill = || {
            *link.buffer.lock().unwrap() = true;
            true
        };
        let plan = marks.plan(*frame, at(start), || true, fill, || busy);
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
        let Self { marks, link, frame } = self;
        marks.park(
            *frame,
            || true,
            || {
                *link.buffer.lock().unwrap() = true;
                true
            },
        );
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
            Started::NotArmed => panic!("a frame not armed"),
        };
        let last = self.link.submit(Work::Frame);
        match told {
            Told::Warm if warmed == Some(true) => {
                let Some(Work::Prewarm(start)) = last else {
                    panic!("told warm with nothing committed");
                };
                if ended {
                    note(&seen.ended);
                    assert!(
                        at(now) < start + KEEP_WARM,
                        "told warm {:?} after the start it was committed for",
                        at(now) - start
                    );
                } else {
                    note(&seen.under_way);
                }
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
        seen, refused, rewake, ended, under_way, gone, unwarmed, waited
    );
}

/// The same, the link given its time: no repeat.
#[test]
fn a_moved_start_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD], |window| window.plan(NEW));
    reached!(seen, refused, rewake, ended);
}

/// The old hook comes at its start, too late: its miss is not the new
/// start's.
#[test]
fn a_late_hook_misses_only_its_own_start() {
    let seen = warm_at_new(&[OLD], |window| window.plan(NEW));
    reached!(seen, refused, ended);
}

/// A wake from elsewhere plans the new start again while the hook may still
/// be committing.
#[test]
fn a_second_wake_changes_nothing() {
    let seen = warm_at_new(&[OLD - LEAD], |window| {
        window.plan(NEW);
        window.plan(NEW)
    });
    reached!(seen, refused, rewake, ended);
}

/// The start moves into the last frame's busy span, armed plain there, then
/// past it.
#[test]
fn a_start_dropped_for_a_busy_gpu_then_moved_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD], |window| {
        assert_eq!(window.wait_start(OLD + 1, true), StartMark::Plain);
        window.plan(NEW)
    });
    reached!(seen, refused, rewake, ended);
}

/// The window parks with nothing due, then is woken.
#[test]
fn a_start_after_an_idle_park_is_warm() {
    let seen = warm_at_new(&[OLD - LEAD], |window| {
        window.park();
        window.plan(NEW)
    });
    reached!(seen, refused, rewake, ended);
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
    reached!(seen, refused, rewake, ended);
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
    reached!(seen, refused, rewake, ended);
}

/// The pre-warm switched off and on again before the frame starts, the old
/// hook on its way.
#[test]
fn a_frame_switched_off_and_on_is_not_the_old_hooks() {
    let seen = beside(&[OLD - LEAD], false, |window, link| {
        window.marks.disarm();
        window.plan(NEW);
        window.produce(NEW);
        link.join().unwrap();
    });
    reached!(seen, refused, unwarmed);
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
    reached!(seen, refused, ended, under_way, unwarmed, waited);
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
    reached!(seen, refused, ended, under_way, unwarmed, waited);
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
    reached!(seen, refused, ended, under_way, unwarmed, waited);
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
    reached!(seen, refused, unwarmed, waited, cold);
}

/// A frame gives up on its commit and the next is armed: the old hook's
/// release, whenever it comes, is not the next frame's. The old hook may
/// take the next frame's buffer, which is then told unwarmed.
#[test]
fn a_release_after_a_wait_that_gave_up_changes_nothing() {
    let seen = beside(&[OLD - LEAD], true, |window, link| {
        window.produce_waiting(OLD, Duration::ZERO);
        window.end_frame();
        window.plan(NEW);
        link.join().unwrap();
        window.link.pass(NEW - LEAD);
        window.produce(NEW);
    });
    reached!(seen, gave_up, ended, unwarmed);
}
