//! The motion gallery: one Soft Rubber window showing every kind of KUI
//! motion, one captioned panel per kind (`gallery.rs`), with a frame
//! readout on stdout. It judges nothing and runs until its window closes.
//!
//! ```text
//! cargo run -p kui-proofs --release --bin motion_gallery
//! ```
//!
//! It is also the window harness for F-446 (an ambient step that lands a
//! refresh late): open it, click `Run ambients` and leave the window alone,
//! so the only frames are the drift's steps.
//!
//! ## The readout
//!
//! A `build config:` line first, then, while frames present, one line a
//! second:
//!
//! ```text
//! motion_gallery: 12.0 s | built 121 shown 121 | period 8.333 ms (120.0 Hz) | late 0 of 119 \
//!   | replans 0 | max produce->present 3.12 ms | amb steps 120 late 0 gaps 1:118 2:1 \
//!   | allocs none 0 own 0
//! ```
//!
//! - `built`, `shown`, `replans`: the window's frames built, presents made
//!   and pacer replans in the second ([`kui_app::WindowCounts`]).
//! - `period`: the display's native refresh period.
//! - `late N of M`: of the `M` frames whose drawable reported its presented
//!   time, the `N` that presented more than half a period after the refresh
//!   their build planned (`initial_link_target`, before any replan).
//! - `max produce->present`: the longest `ProduceStart -> PresentCalled`.
//! - `amb steps`: frames built only for an ambient step: no node visited,
//!   no input, an animation frame, no geometry change. `late` as above;
//!   `gaps R:C` counts `C` pairs of back-to-back steps presented `R`
//!   refreshes apart. The gallery's drift changes perceptibly every
//!   2.6 ms, under any display's period, so it steps every refresh: in a
//!   drift-only window every gap should be 1, and a gap of 2 or more is a
//!   step that landed a refresh late (F-446), even when the pacer moved its
//!   target before the build, which `late` cannot see.
//! - `allocs`: the UI thread's allocations in `AllocRegion::None` (app,
//!   core, widgets) and `AllocRegion::Own` (renderer) since the last line,
//!   as of its last frame hook (the first line includes the window's
//!   opening).
//!
//! When frames stop, one `idle` line; when the window closes, one `summary`
//! line over the whole run, which also counts the ambient gaps over one
//! refresh (`over 1 refresh: N`). Quitting from the menu (Cmd+Q) ends the
//! process inside `kui_app::run`, so close the window to see it.
//!
//! The hooks allocate nothing per frame: they store into atomics a reader
//! thread folds once a second.

#[path = "../gallery.rs"]
mod gallery;
#[allow(dead_code)]
#[path = "../showcase.rs"]
mod showcase;

use std::fmt::Write as _;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kui_app::{FrameProbe, SetupCx, WindowCounts, WindowTimings, run};
use kui_counters::alloc::{Counting, Snapshot};
use kui_frame::FrameKind;
use kui_frame::timings::{FrameClass, FrameOutcome, FrameStage, FrameTimings, PresentedSource};
use kui_render::regions::AllocRegion;

#[global_allocator]
static ALLOC: Counting = Counting::tagged(kui_render::regions::current_index);

/// Probe slots, by frame id: a slot is written again only this many frames
/// later, far past the second a read lags by.
const SLOTS: usize = 4_096;
/// The timings ring's capacity: over four seconds at 240 Hz.
const RING: usize = 1_024;
/// How often a line prints while frames present.
const TICK: Duration = Duration::from_secs(1);
/// A record this close to the newest waits for its presented time, unless
/// it has it (or the window went idle).
const HOLD: u64 = 8;
/// Gap buckets, in refreshes; the last one holds that many and more.
const GAPS: usize = 16;

/// What the hooks kept of one frame's build.
#[derive(Default)]
struct Slot {
    frame_id: AtomicU64,
    target_ns: AtomicU64,
    visited: AtomicU64,
}

/// The hooks' shared store: written on the UI thread, read once a second.
struct Probe {
    slots: Box<[Slot]>,
    /// The build in flight's planned refresh, before any replan.
    target_ns: AtomicU64,
    /// The cumulative node visits before the build in flight.
    visits_before: AtomicU64,
    /// The UI thread's cumulative allocations, as of its last hook.
    allocs_none: AtomicU64,
    allocs_own: AtomicU64,
}

impl Probe {
    fn new() -> Self {
        Self {
            slots: (0..SLOTS).map(|_| Slot::default()).collect(),
            target_ns: AtomicU64::new(0),
            visits_before: AtomicU64::new(0),
            allocs_none: AtomicU64::new(0),
            allocs_own: AtomicU64::new(0),
        }
    }

    fn slot(&self, frame_id: u64) -> &Slot {
        &self.slots[(frame_id % SLOTS as u64) as usize]
    }

    /// Keep the UI thread's allocation counts (a per-thread read: no
    /// allocation, no lock).
    fn note_allocs(&self) {
        let now = Snapshot::now();
        self.allocs_none.store(
            now.region(AllocRegion::None as usize).allocs,
            Ordering::Relaxed,
        );
        self.allocs_own.store(
            now.region(AllocRegion::Own as usize).allocs,
            Ordering::Relaxed,
        );
    }

    fn allocs(&self) -> Allocs {
        Allocs {
            none: self.allocs_none.load(Ordering::Relaxed),
            own: self.allocs_own.load(Ordering::Relaxed),
        }
    }

    /// What the hooks kept of frame `frame_id`'s build, if its slot still
    /// holds it.
    fn seen(&self, frame_id: u64) -> Option<Seen> {
        let slot = self.slot(frame_id);
        if slot.frame_id.load(Ordering::Acquire) != frame_id {
            return None;
        }
        Some(Seen {
            target_ns: slot.target_ns.load(Ordering::Relaxed),
            visited: slot.visited.load(Ordering::Relaxed),
        })
    }
}

/// The window's frame hooks over `probe`: they store, and allocate nothing.
fn hooks(probe: &Arc<Probe>) -> FrameProbe {
    let before = Arc::clone(probe);
    let after = Arc::clone(probe);
    let presented = Arc::clone(probe);
    FrameProbe {
        before: Box::new(move |_lease, _frame_id, target_ns, visits| {
            before.target_ns.store(target_ns, Ordering::Relaxed);
            before
                .visits_before
                .store(visits.nodes_visited(), Ordering::Relaxed);
        }),
        after: Box::new(move |frame_id, visits, _present| {
            let visited = visits
                .nodes_visited()
                .saturating_sub(after.visits_before.load(Ordering::Relaxed));
            let slot = after.slot(frame_id);
            slot.target_ns
                .store(after.target_ns.load(Ordering::Relaxed), Ordering::Relaxed);
            slot.visited.store(visited, Ordering::Relaxed);
            slot.frame_id.store(frame_id, Ordering::Release);
            after.note_allocs();
        }),
        presented: Some(Box::new(move |_frame_id, _replanned| {
            presented.note_allocs();
        })),
    }
}

/// A frame's build, as the hooks saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// The refresh its build planned, before any replan.
    target_ns: u64,
    /// Nodes visited in its build.
    visited: u64,
}

/// The UI thread's allocation counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Allocs {
    none: u64,
    own: u64,
}

impl Allocs {
    const fn since(self, earlier: Self) -> Self {
        Self {
            none: self.none.saturating_sub(earlier.none),
            own: self.own.saturating_sub(earlier.own),
        }
    }
}

/// The window's counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    built: u64,
    shown: u64,
    replans: u64,
}

impl Counts {
    fn of(counts: &WindowCounts) -> Self {
        Self {
            built: counts.builds(),
            shown: counts.frames(),
            replans: counts.replans(),
        }
    }

    const fn since(self, earlier: Self) -> Self {
        Self {
            built: self.built.saturating_sub(earlier.built),
            shown: self.shown.saturating_sub(earlier.shown),
            replans: self.replans.saturating_sub(earlier.replans),
        }
    }
}

/// What the frame records folded so far show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tally {
    /// Records with the drawable's own presented time.
    timed: u64,
    /// Of those, presented more than half a period past the planned refresh.
    late: u64,
    /// The newest native period seen.
    period_ns: u64,
    /// The longest `ProduceStart -> PresentCalled`.
    max_produce_ns: u64,
    /// Frames built only for an ambient step.
    amb: u64,
    /// Of those, timed and late.
    amb_late: u64,
    /// Back-to-back ambient steps, by refreshes apart.
    gaps: [u64; GAPS],
}

/// Whether `rec` is a frame built only for an ambient step: no node
/// visited, no input, an animation frame, no geometry change.
fn ambient_step(rec: &FrameTimings, seen: Option<Seen>) -> bool {
    seen.is_some_and(|s| s.visited == 0)
        && rec.input_count == 0
        && rec.kind == Some(FrameKind::Animation)
        && !rec.class.contains(FrameClass::GEOMETRY)
}

/// Refreshes from `earlier_ns` to `later_ns`, to the nearest.
const fn refreshes(earlier_ns: u64, later_ns: u64, period_ns: u64) -> u64 {
    if period_ns == 0 {
        return 0;
    }
    (later_ns.saturating_sub(earlier_ns) + period_ns / 2) / period_ns
}

impl Tally {
    /// Fold record `rec`, built as `seen`; `chain` is the last ambient
    /// step's presented time while the records folded since are all steps.
    fn fold(&mut self, rec: &FrameTimings, seen: Option<Seen>, chain: &mut Option<u64>) {
        let period = rec.native_period_ns;
        if period > 0 {
            self.period_ns = period;
        }
        if let Some(span) = rec.span_ns(FrameStage::ProduceStart, FrameStage::PresentCalled) {
            self.max_produce_ns = self.max_produce_ns.max(span);
        }
        let timed = rec.outcome == FrameOutcome::Submitted
            && rec.presented_source == PresentedSource::DrawablePresentedTime
            && rec.presented_ns > 0;
        let target = seen.map_or(rec.link_target, |s| s.target_ns);
        let late = timed && target > 0 && rec.presented_ns > target + period / 2;
        self.timed += u64::from(timed);
        self.late += u64::from(late);
        if !ambient_step(rec, seen) {
            *chain = None;
            return;
        }
        self.amb += 1;
        self.amb_late += u64::from(late);
        if !timed {
            *chain = None;
            return;
        }
        if let Some(earlier) = *chain {
            let gap = refreshes(earlier, rec.presented_ns, period) as usize;
            self.gaps[gap.min(GAPS - 1)] += 1;
        }
        *chain = Some(rec.presented_ns);
    }

    fn merge(&mut self, other: &Self) {
        self.timed += other.timed;
        self.late += other.late;
        if other.period_ns > 0 {
            self.period_ns = other.period_ns;
        }
        self.max_produce_ns = self.max_produce_ns.max(other.max_produce_ns);
        self.amb += other.amb;
        self.amb_late += other.amb_late;
        for (gap, more) in self.gaps.iter_mut().zip(other.gaps) {
            *gap += more;
        }
    }

    /// Back-to-back ambient steps more than one refresh apart: each a step
    /// that missed the refresh after the one before (the gallery's drift
    /// steps every refresh).
    fn missed(&self) -> u64 {
        self.gaps[2..].iter().sum()
    }
}

/// `ns` in milliseconds.
fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// The line's shared middle: period, lateness, replans, produce time,
/// ambient steps.
fn body(out: &mut String, counts: Counts, tally: &Tally) {
    if tally.period_ns == 0 {
        out.push_str(" | period ?");
    } else {
        let _ = write!(
            out,
            " | period {:.3} ms ({:.1} Hz)",
            ms(tally.period_ns),
            1e9 / tally.period_ns as f64
        );
    }
    let _ = write!(
        out,
        " | late {} of {} | replans {} | max produce->present {:.2} ms | amb steps {} late {} gaps",
        tally.late,
        tally.timed,
        counts.replans,
        ms(tally.max_produce_ns),
        tally.amb,
        tally.amb_late,
    );
    let mut any = false;
    for (gap, &n) in tally.gaps.iter().enumerate().filter(|&(_, &n)| n > 0) {
        any = true;
        let plus = if gap == GAPS - 1 { "+" } else { "" };
        let _ = write!(out, " {gap}{plus}:{n}");
    }
    if !any {
        out.push_str(" -");
    }
}

/// The once-a-second line.
fn line(at: Duration, counts: Counts, tally: &Tally, allocs: Allocs) -> String {
    let mut out = format!(
        "motion_gallery: {:.1} s | built {} shown {}",
        at.as_secs_f64(),
        counts.built,
        counts.shown
    );
    body(&mut out, counts, tally);
    let _ = write!(out, " | allocs none {} own {}", allocs.none, allocs.own);
    out
}

/// The line when frames stop.
fn idle_line(at: Duration) -> String {
    format!(
        "motion_gallery: {:.1} s | idle (no frame built or shown)",
        at.as_secs_f64()
    )
}

/// The line when the window closes.
fn summary(at: Duration, counts: Counts, tally: &Tally, allocs: Allocs) -> String {
    let mut out = format!(
        "motion_gallery: summary {:.1} s | built {} shown {}",
        at.as_secs_f64(),
        counts.built,
        counts.shown
    );
    body(&mut out, counts, tally);
    let _ = write!(out, " (over 1 refresh: {})", tally.missed());
    let _ = write!(out, " | allocs none {} own {}", allocs.none, allocs.own);
    out
}

/// The reader thread: folds the frame records and prints the lines.
struct Readout {
    counts: Arc<WindowCounts>,
    timings: Arc<WindowTimings>,
    probe: Arc<Probe>,
    stop: Arc<AtomicBool>,
    /// The ring's copy, reused.
    records: Vec<FrameTimings>,
    /// The lowest frame id not yet folded.
    next: u64,
    /// See [`Tally::fold`].
    chain: Option<u64>,
}

impl Readout {
    /// Fold the records not yet folded into `tally`: all of them when
    /// `all`, else up to the first still waiting for its presented time.
    fn scan(&mut self, tally: &mut Tally, all: bool) {
        self.records.clear();
        self.timings.ring().latest(RING, &mut self.records);
        let newest = self.records.last().map_or(0, |rec| rec.frame_id);
        for rec in &self.records {
            if rec.frame_id < self.next {
                continue;
            }
            let ready = all
                || rec.frame_id + HOLD <= newest
                || rec.outcome != FrameOutcome::Submitted
                || matches!(
                    rec.presented_source,
                    PresentedSource::DrawablePresentedTime | PresentedSource::DrawableMissing
                );
            if !ready {
                break;
            }
            tally.fold(rec, self.probe.seen(rec.frame_id), &mut self.chain);
            self.next = rec.frame_id + 1;
        }
    }

    fn run(mut self) {
        let opened = Instant::now();
        let first = Counts::of(&self.counts);
        let first_allocs = self.probe.allocs();
        let (mut last, mut allocs) = (first, first_allocs);
        let mut total = Tally::default();
        let mut due = opened + TICK;
        let mut idle = false;
        loop {
            let stopping = self.stop.load(Ordering::Acquire);
            let now = Instant::now();
            if !stopping && now < due {
                thread::park_timeout(due - now);
                continue;
            }
            due = (due + TICK).max(now);
            let counts = Counts::of(&self.counts);
            let moved = counts.since(last);
            last = counts;
            let busy = moved.built > 0 || moved.shown > 0;
            let mut second = Tally::default();
            self.scan(&mut second, !busy || stopping);
            total.merge(&second);
            let now_allocs = self.probe.allocs();
            let allocated = now_allocs.since(allocs);
            allocs = now_allocs;
            if busy {
                idle = false;
                println!("{}", line(opened.elapsed(), moved, &second, allocated));
            } else if !idle {
                idle = true;
                println!("{}", idle_line(opened.elapsed()));
            }
            if stopping {
                break;
            }
        }
        println!(
            "{}",
            summary(
                opened.elapsed(),
                last.since(first),
                &total,
                allocs.since(first_allocs)
            )
        );
    }
}

fn main() -> ExitCode {
    let testing =
        kui_app::TESTING_ENABLED || kui_render::TESTING_ENABLED || kui_host::TESTING_ENABLED;
    println!(
        "build config: kui-app/metrics={}, kui-core/mutants={}, testing={}",
        kui_app::METRICS_ENABLED,
        kui_core::MUTANTS_ENABLED,
        testing,
    );
    let fonts = Arc::new(
        kui_text::FontLibraryBuilder::default()
            .system_fonts(kui_text::SystemFonts::Curated)
            .build(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let reader_stop = Arc::clone(&stop);
    let (handle_tx, handle_rx) = mpsc::channel();
    let opened = run(gallery::options(fonts), move |cx: &mut SetupCx<'_>| {
        let probe = Arc::new(Probe::new());
        cx.set_frame_probe(hooks(&probe));
        let readout = Readout {
            counts: cx.counts(),
            timings: cx.attach_timings(RING),
            probe,
            stop: reader_stop,
            records: Vec::with_capacity(RING),
            next: 0,
            chain: None,
        };
        match thread::Builder::new()
            .name("motion-gallery-readout".to_owned())
            .spawn(move || readout.run())
        {
            Ok(handle) => {
                let _ = handle_tx.send(handle);
            }
            Err(error) => eprintln!("motion_gallery: no readout ({error})"),
        }
        gallery::root(cx)
    });
    stop.store(true, Ordering::Release);
    if let Ok(handle) = handle_rx.try_recv() {
        handle.thread().unpark();
        let _ = handle.join();
    }
    match opened {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("motion_gallery: {error}");
            ExitCode::from(2)
        }
    }
}
