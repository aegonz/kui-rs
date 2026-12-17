//! The motion gallery: one Soft Rubber window showing every kind of KUI
//! motion, one captioned panel per kind (`gallery.rs`), with a frame
//! readout on stdout. It judges nothing and runs until its window closes.
//!
//! ```text
//! cargo run -p kui-proofs --release --bin motion_gallery [-- --ambients] [--tour]
//! cargo run -p kui-proofs --release --bin motion_gallery -- --lone | --lone-leg
//! ```
//!
//! It is also the window harness for F-446 (an ambient step that lands a
//! refresh late): open it with `--ambients` (or click `Run ambients`) and
//! leave the window alone, so the only frames are the drift's steps. With
//! the flag the check runs as a script, with no pointer in the window
//! (F-671); through LaunchServices, `open <bundle> --args --ambients`.
//! With `--tour` the gallery also moves its own window across every
//! display, into full screen and out, and closes it (F-690, `tour.rs`), so
//! the check runs with nobody at the screen.
//!
//! With `--lone` (F-759 row 18) the gallery opens still and ticks a lane at
//! set instants on its own short tour, each display 20 s at 1 Hz, then
//! closes: each tick is one lone frame (`lone.rs`). `--lone-leg` adds
//! F-807's leg, about 15 minutes in five parts on the fastest display whose
//! rate is fixed. Neither goes with `--tour` or `--ambients`.
//!
//! ## The readout
//!
//! A `build config:` line, a note on `allocs untagged`, the `ambients:`
//! and `tour:` switches and the readout's `clock` (its 0 in Unix time, to
//! match the lines to outside samples) first, then, while frames present,
//! one line a second:
//!
//! ```text
//! motion_gallery: 12.0 s | built 121 shown 121 | period 8.333 ms (120.0 Hz) | late 0 of 119 \
//!   floor 2 changes 0 unread 0 | glass err 0 of 119 slew 0 x 0 | replans 0 kept 0 probes 0 \
//!   latch 0 | max produce->present 3.12 ms wait 0.21 ms | land 2:119 \
//!   | no-visit 120 late 0 gaps 1:118 2:1 | allocs untagged 0 own 0 \
//!   | window 120 Hz adaptive windowed visible changed 0 | tour A hold \
//!   | space active app active
//! ```
//!
//! - `built`, `shown`, `replans`: the window's frames built, presents made
//!   and pacer replans in the second ([`kui_app::WindowCounts`]).
//! - `kept` (F-707): judged frames late (below) that the pacer did not move
//!   after their build (its rule 7, which moves a frame whose drawable came
//!   held to a later refresh, at most two in a row).
//! - `probes` (F-707): the pacer's probes in the second, as its readings
//!   report them ([`kui_app::FrameProbe::paced`]): the one-target skips that
//!   test whether the floor is a queue (its rule 4). Each probe repeats a
//!   refresh: one no-visit gap of 2 with no late frame.
//! - `period`: the display's native refresh period, followed by `slot` only
//!   when the frames' slot (`link_target - link_timestamp`) differs from it
//!   by more than an eighth. The slot is the display link's on an unpaced
//!   frame and the pacer's grid period on a paced one, so a link the OS
//!   runs below the display's rate shows only on unpaced frames. The gaps
//!   below count native refreshes: on a slower slot every gap reads 2 or
//!   more.
//! - `late N of M floor F changes C unread U`: of the `M` frames whose
//!   drawable reported its presented time and that have a floor to judge
//!   them by, the `N` that reached the glass more whole refreshes after the
//!   refresh their build planned (`initial_link_target`, before any
//!   replan) than their record's floor. That is the pacer's own floor
//!   after its reading of the frame (`FrameTimings::pace`, F-451): a paced
//!   frame lands floor·T after its target (floor 2 on a 120 Hz panel,
//!   F-449), and the pacer counts it late only past its floor (its rule 4),
//!   as `f165_read` reads it. An unpaced frame (the slots: a display with no
//!   period) is judged against floor 0, and the floor then reads 0.
//!   A display move resets the pacer's floor at once. `F` is the floor of
//!   the line's newest judged frame (`?` before one), `C` the times it
//!   changed between judged frames, and `U` the timed paced frames the
//!   pacer did not read (a window's first frames and those after a display
//!   change, planned before its grid had an anchor), which are not judged.
//!   A step to a deeper path reads late until the pacer's floor follows it.
//! - `glass err E of G`: of the `G` paced frames whose drawable reported its
//!   presented time, the `E` that reached the glass half a refresh or more
//!   from the pacer's glass estimate (`FrameTimings::glass_ns`, F-449), the
//!   time their animations sampled at: 0 when what each frame shows is the
//!   instant it is seen. A frame late past its floor, the window's first
//!   frames (unread, sampled at the target) and the frames while the
//!   estimate follows a floor change (8 a refresh) read off, so the bar is
//!   0 on the lines after the estimate has converged. A frame is judged by
//!   the stamp its build sampled at (`FrameProbe::before`'s), so a frame
//!   the pacer moved (its rule 7, counted under `replans`), whose record
//!   carries the moved estimate, reads off by the move. Of the errors on
//!   frames not late (F-707), `slew` counts those whose estimate was still
//!   following a floor change (its offset after the target was not the
//!   frame's floor times the period, by a sixteenth of a period or more),
//!   and `x` the rest: glass errors neither lateness nor a floor change
//!   explains. An unread frame's error is in neither.
//! - `latch` (F-691 b): judged frames late that the pacer did not move and
//!   whose `ProduceStart -> PresentCalled` took under half a period: a call
//!   made in time that missed its latch.
//! - `max produce->present`: the longest `ProduceStart -> PresentCalled`;
//!   `wait`, the longest acquire (`Published -> Acquired`), which a held
//!   drawable makes long (F-707).
//! - `land D:C` (F-707): `C` frames the pacer read `D` refreshes after the
//!   target it read them against (its reading's `late`, after a move), `4+`
//!   for four or more: the depths the floor is the lowest of.
//! - `no-visit`: animation frames that visited no node, with no input and
//!   no geometry change: an ambient's steps, but also a cue effect's
//!   particles once its key's ease has ended, and a palette fade. `late` as
//!   above; `gaps R:C` counts `C` pairs of back-to-back no-visit frames
//!   presented `R` refreshes apart.
//!
//!   For F-446, run with `--ambients` (or click `Run ambients`) and leave
//!   the window alone: the only no-visit frames are then the drift's steps.
//!   The drift changes perceptibly every 2.6 ms, under any display's
//!   period, so it steps every refresh: every gap should be 1, and a gap of
//!   2 or more is a step that landed a refresh late, even when the pacer
//!   moved its target before the build, which `late` cannot see.
//! - `allocs`: the UI thread's allocations since the last line, as of its
//!   last frame hook: `untagged` in no region (`AllocRegion::None`): the
//!   app, core and widgets, and wgpu's calls on kui-host's present path,
//!   the known source of a steady frame's (F-448); `own` in
//!   `AllocRegion::Own` (the renderer). The first line counts from the UI
//!   thread's start, the window's opening included.
//! - `window`: the window's state as the line prints (F-690): its
//!   display, named by refresh as the pacer reads it (`120 Hz adaptive`,
//!   `165 Hz fixed`; `no display` off every screen, `?` before the first
//!   read), `windowed` or `full-screen`, `visible` or `occluded` (no part
//!   of it visible), and `changed N`, the times that state changed since
//!   the line before. The window is read on the main thread four times a
//!   second, so a change shows on the line it happened in or the next. A
//!   hidden window builds no frame and prints no line, so its seconds are
//!   missing from the readout, not marked: the `idle` line carries the
//!   window field too, and the next line that prints counts the changes.
//! - `tour`: with `--tour`, the arm the tour is on as the line prints,
//!   `seek` while it moves the window there and `hold` once it is there
//!   and visible, or `done`. The tour also prints a `tour` line at each
//!   step on the same clock: its plan, each command, each arrival, an
//!   `occluded at arrival` (in its place, not visible: the hold waits for
//!   visible), the full-screen entry's wait on this clock (F-759 (6)), a
//!   skip.
//! - `space` (F-759 (5), last, so the fields before it keep their
//!   places): `active` when the window is on the active Space
//!   (`isOnActiveSpace`), else `inactive`; `app`, `active` when the app is
//!   (`NSApp.isActive`); `?` before the first read. Neither counts in
//!   `changed`.
//!
//! ## The trace
//!
//! With `KUI_GALLERY_TRACE=<file>` (F-707) the reader thread also writes one
//! CSV row for each frame it folds, after a header naming the columns: its
//! id, its presented time and its build's target (ms from the readout's 0),
//! its depth after that target, the pacer's floor, `late`, the pacer's own
//! reading (`pace_late`), its glass estimate's offset after the target
//! (µs), its glass error (refreshes) and `slew` (1 slew, 0 `x`, empty when
//! the error is neither), whether the pacer moved it, what the pacer's
//! reading of it decided (`skip` targets, `probe`, floor `rise`, rise
//! `check`) and what the frames started since the reading before did
//! (`wake_since` replans, `held_since` drawables that kept their plan, build
//! `overrun_since`s, `drop_since` skips or probes dropped after idle: they
//! land on the row of the next frame the pacer read, one to three frames
//! after the frame they belong to), the acquire's wait, the call lead (its
//! target less its present call's return, µs), its produce time (µs), the
//! scheduler's kind and `no_visit`. Then, for the lone frames and the
//! pacer's lowest floor (F-807): the lone tick the frame applied (`tick`,
//! its `leg` and when it was due, `tick_ms`, on the readout's clock; empty
//! with none), what the pacer read the frame with (`after_idle`, the
//! `lead` it was planned for, the path's `lowest` and its `recheck`, and
//! while that lowest is unconfirmed the one it stands in for and that one's
//! recheck: kui-frame's `ReadingContext`), and the pacer's rule-4 counts
//! the reading moved (`restore`, `confirm`, `shallow_held`,
//! `shallow_dropped`, `check_dropped`), each on the row of the frame read,
//! as the events above. An empty field is not known.
//!
//! When frames stop, an `after the last frame` line if that second still
//! folded a held-back frame or counted an allocation (a `presented` hook
//! can land after the last build was counted, so one can follow the `idle`
//! line too), then one `idle` line. When the window closes, one `summary`
//! line over the whole run, which also counts the gaps over one refresh
//! (`over 1 refresh: N`), labels its allocations `since start` and ends
//! with the pacer's rule-4 totals (`rule 4 restores N confirms N shallow
//! held N dropped N checks dropped N`): the trace's columns sum to them but
//! for counts a reading with no lateness moved.
//! Quitting from the menu (Cmd+Q) prints it too: `kui_app::run` returns
//! on every way out.
//!
//! The hooks allocate nothing per frame: they store into atomics a reader
//! thread folds once a second. The pacer's readings reach them only with
//! the `metrics` feature, as the rest of the readout.

#[path = "../gallery.rs"]
mod gallery;
#[path = "../lone.rs"]
mod lone;
#[allow(dead_code)]
#[path = "../showcase.rs"]
mod showcase;
#[path = "../tour.rs"]
mod tour;

use std::fmt::{self, Write as _};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kui_app::{FrameProbe, SetupCx, WindowCounts, WindowTimings, run};
use kui_core::inbox::{Inbox, Tail};
use kui_counters::alloc::{Counting, Snapshot};
use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, PaceSample, PresentedSource};
use kui_frame::{
    FrameKind, LeadCause, PaceCounts, ReadingContext, RecheckState, refreshes_after_target,
};
use kui_host::metrics::FrameTimingsRing;
use kui_render::regions::AllocRegion;
use tour::Watch;

#[global_allocator]
static ALLOC: Counting = Counting::tagged(kui_render::regions::current_index);

/// Probe slots, by frame id: a slot is written again only this many frames
/// later, far past the second a read lags by.
const SLOTS: usize = 4_096;
/// The timings ring's capacity: over four seconds at 240 Hz.
const RING: usize = 1_024;
/// The start banner's note on `allocs untagged`.
const UNTAGGED_NOTE: &str =
    "allocs untagged: in no region; known source: wgpu on kui-host's present path (F-448)";
/// How often a line prints while frames present.
const TICK: Duration = Duration::from_secs(1);
/// A record this close to the newest waits for its presented time, unless
/// it has it (or the window went idle).
const HOLD: u64 = 8;
/// Gap buckets, in refreshes; the last one holds that many and more.
const GAPS: usize = 16;
/// Landing buckets (F-707), in refreshes after the target the pacer read a
/// frame against; the last one holds that many and more.
const LAND: usize = 5;
/// A glass estimate this far or farther from the frame's floor times the
/// period is still following a floor change (F-707): `1/16` of a period.
/// The estimate moves at least an eighth of a refresh a frame while it
/// follows one (kui-frame's `GLASS_SLEW_DIV`), and the period the pacer's
/// grid learns sits within microseconds of the native one.
const SLEW_DIV: u64 = 16;
/// The environment variable naming the per-frame trace's file (F-707).
const TRACE_ENV: &str = "KUI_GALLERY_TRACE";
/// The trace's header: one row a folded frame ([`Trace::row`]).
const TRACE_HEADER: &str = "frame,presented_ms,target_ms,depth,floor,late,pace_late,\
offset_us,glass_err,slew,moved,skip,probe,rise,check,wake_since,held_since,overrun_since,\
drop_since,wait_us,lead_us,produce_us,kind,no_visit,tick,leg,tick_ms,after_idle,lead,lowest,\
recheck,unconfirmed,unconfirmed_recheck,restore,confirm,shallow_held,shallow_dropped,check_dropped";

/// What the hooks kept of one frame's build.
#[derive(Default)]
struct Slot {
    frame_id: AtomicU64,
    target_ns: AtomicU64,
    sample_ns: AtomicU64,
    visited: AtomicU64,
    /// The pacer moved it after its build (rule 7): the `presented` hook's.
    moved: AtomicBool,
    /// What the pacer's reading of it decided ([`Events::pack`]): the
    /// `paced` hook's; 0 before it.
    events: AtomicU64,
    /// Its rule-4 counts ([`Lowest::pack`]): the `paced` hook's.
    lowest: AtomicU64,
    /// What the pacer read it with ([`Context::pack`]): the `paced`
    /// hook's; 0 before it.
    context: AtomicU64,
    /// The lone tick its build applied ([`lone::Tick::pack`]); 0 for none.
    tick: AtomicU64,
}

/// What the pacer's counts gained at one reading of a frame (F-707), each
/// held to 255: what that reading decided (a skip, a probe, a floor rise,
/// a rise check), and what the frames started since the reading before did
/// (late-wake replans, drawables kept or overrun at their acquire, skips or
/// probes dropped after idle).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Events {
    /// Targets the drain rule skipped, counted whole when the skip is
    /// decided: the refreshes a frame's own target left empty count
    /// among them, so they are not all repeats the pacer chose.
    skip: u8,
    /// Probes: one-target skips that test the floor.
    probe: u8,
    /// Floor rises.
    rise: u8,
    /// Rise checks started.
    check: u8,
    /// Plans given up for a late wake (the pacer's `replans`).
    wake: u8,
    /// Frames whose drawable came after their call, held, that kept their
    /// plan (rule 7's limit).
    held: u8,
    /// Frames whose own build overran their call with a free drawable.
    overrun: u8,
    /// Targets of skips or probes due that a frame after idle dropped, and
    /// of probes a path change dropped: mostly no queue was left for them,
    /// so they repeated no refresh; but a frame the skip itself moved past
    /// the after-idle edge (plain, or a present deadline's) counts here
    /// too, and the refreshes it was moved by were repeated.
    drop: u8,
}

impl Events {
    /// No events (the tests' starting point; a slot's 0 before its
    /// reading).
    #[cfg(test)]
    const NONE: Self = Self {
        skip: 0,
        probe: 0,
        rise: 0,
        check: 0,
        wake: 0,
        held: 0,
        overrun: 0,
        drop: 0,
    };

    /// What `after` gained over `before`.
    fn between(before: &PaceCounts, after: &PaceCounts) -> Self {
        let gain = |was: u64, now: u64| u8::try_from(now.saturating_sub(was)).unwrap_or(u8::MAX);
        Self {
            skip: gain(before.skipped_targets, after.skipped_targets),
            probe: gain(before.probes, after.probes),
            rise: gain(before.floor_rises, after.floor_rises),
            check: gain(before.rise_checks, after.rise_checks),
            wake: gain(before.replans, after.replans),
            held: gain(before.acquire_kept, after.acquire_kept),
            overrun: gain(before.acquire_overruns, after.acquire_overruns),
            drop: gain(before.dropped_after_idle, after.dropped_after_idle),
        }
    }

    /// One word for an atomic.
    const fn pack(self) -> u64 {
        self.skip as u64
            | (self.probe as u64) << 8
            | (self.rise as u64) << 16
            | (self.check as u64) << 24
            | (self.wake as u64) << 32
            | (self.held as u64) << 40
            | (self.overrun as u64) << 48
            | (self.drop as u64) << 56
    }

    /// The events `word` packs.
    const fn unpack(word: u64) -> Self {
        Self {
            skip: word as u8,
            probe: (word >> 8) as u8,
            rise: (word >> 16) as u8,
            check: (word >> 24) as u8,
            wake: (word >> 32) as u8,
            held: (word >> 40) as u8,
            overrun: (word >> 48) as u8,
            drop: (word >> 56) as u8,
        }
    }
}

/// The pacer's rule-4 counts gained at one reading of a frame (F-805,
/// F-806; F-807), each held to 255: lowests a reading lowered that came
/// back, or that steady readings confirmed; readings below the lowest held,
/// and those of them dropped; rise checks dropped after idle or left twice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Lowest {
    restore: u8,
    confirm: u8,
    shallow_held: u8,
    shallow_dropped: u8,
    check_dropped: u8,
}

impl Lowest {
    /// No counts (the tests' starting point).
    #[cfg(test)]
    const NONE: Self = Self {
        restore: 0,
        confirm: 0,
        shallow_held: 0,
        shallow_dropped: 0,
        check_dropped: 0,
    };

    /// The pacer's rule-4 counts so far, in the columns' order.
    const fn totals(counts: &PaceCounts) -> [u64; 5] {
        [
            counts.lowest_restores,
            counts.lowest_confirms,
            counts.shallow_held,
            counts.shallow_dropped,
            counts.rise_checks_dropped,
        ]
    }

    /// What `after` gained over `before`.
    fn between(before: &PaceCounts, after: &PaceCounts) -> Self {
        let gain = |was: u64, now: u64| u8::try_from(now.saturating_sub(was)).unwrap_or(u8::MAX);
        Self {
            restore: gain(before.lowest_restores, after.lowest_restores),
            confirm: gain(before.lowest_confirms, after.lowest_confirms),
            shallow_held: gain(before.shallow_held, after.shallow_held),
            shallow_dropped: gain(before.shallow_dropped, after.shallow_dropped),
            check_dropped: gain(before.rise_checks_dropped, after.rise_checks_dropped),
        }
    }

    const fn pack(self) -> u64 {
        self.restore as u64
            | (self.confirm as u64) << 8
            | (self.shallow_held as u64) << 16
            | (self.shallow_dropped as u64) << 24
            | (self.check_dropped as u64) << 32
    }

    const fn unpack(word: u64) -> Self {
        Self {
            restore: word as u8,
            confirm: (word >> 8) as u8,
            shallow_held: (word >> 16) as u8,
            shallow_dropped: (word >> 24) as u8,
            check_dropped: (word >> 32) as u8,
        }
    }
}

/// What the pacer read a frame with (kui-frame's [`ReadingContext`]), in
/// one word: floors held to an `i8`, which no path's floor reaches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Context(ReadingContext);

impl Context {
    /// A recheck's state as 1 to 5; 0 for none.
    const fn recheck_code(state: Option<RecheckState>) -> u64 {
        match state {
            None => 0,
            Some(RecheckState::Armed { last: false }) => 1,
            Some(RecheckState::Armed { last: true }) => 2,
            Some(RecheckState::Running { last: false }) => 3,
            Some(RecheckState::Running { last: true }) => 4,
            Some(RecheckState::Done) => 5,
        }
    }

    const fn recheck_of(code: u64) -> Option<RecheckState> {
        match code {
            1 => Some(RecheckState::Armed { last: false }),
            2 => Some(RecheckState::Armed { last: true }),
            3 => Some(RecheckState::Running { last: false }),
            4 => Some(RecheckState::Running { last: true }),
            5 => Some(RecheckState::Done),
            _ => None,
        }
    }

    /// A recheck's state in the trace.
    const fn recheck_name(state: Option<RecheckState>) -> &'static str {
        match state {
            None => "",
            Some(RecheckState::Armed { last: false }) => "armed",
            Some(RecheckState::Armed { last: true }) => "armed-last",
            Some(RecheckState::Running { last: false }) => "running",
            Some(RecheckState::Running { last: true }) => "running-last",
            Some(RecheckState::Done) => "done",
        }
    }

    const fn lead_code(lead: LeadCause) -> u64 {
        match lead {
            LeadCause::Warm => 0,
            LeadCause::AfterIdle => 1,
            LeadCause::Unwarmed => 2,
            LeadCause::Recheck => 3,
            LeadCause::Check => 4,
            LeadCause::KeepAlive => 5,
        }
    }

    const fn lead_of(code: u64) -> LeadCause {
        match code {
            1 => LeadCause::AfterIdle,
            2 => LeadCause::Unwarmed,
            3 => LeadCause::Recheck,
            4 => LeadCause::Check,
            5 => LeadCause::KeepAlive,
            _ => LeadCause::Warm,
        }
    }

    /// A floor's byte, with bit 8 saying it is there.
    fn floor_code(floor: Option<i64>) -> u64 {
        floor.map_or(0, |floor| {
            let clamped = i8::try_from(floor).unwrap_or(if floor < 0 { i8::MIN } else { i8::MAX });
            0x100 | u64::from(clamped as u8)
        })
    }

    const fn floor_of(code: u64) -> Option<i64> {
        if code & 0x100 == 0 {
            None
        } else {
            Some((code as u8) as i8 as i64)
        }
    }

    /// One word, never 0 (bit 0 says it was read).
    fn pack(self) -> u64 {
        let c = self.0;
        let (stood_for, its_recheck) = c
            .unconfirmed
            .map_or((None, None), |(lowest, recheck)| (Some(lowest), recheck));
        1 | u64::from(c.after_idle) << 1
            | Self::lead_code(c.lead) << 2
            | Self::recheck_code(c.recheck) << 5
            | Self::floor_code(c.lowest) << 8
            | u64::from(c.unconfirmed.is_some()) << 17
            | Self::recheck_code(its_recheck) << 18
            | Self::floor_code(stood_for) << 24
    }

    /// The context `word` packs; `None` for 0.
    const fn unpack(word: u64) -> Option<Self> {
        if word & 1 == 0 {
            return None;
        }
        let unconfirmed = if word >> 17 & 1 == 1 {
            match Self::floor_of(word >> 24 & 0x1ff) {
                Some(lowest) => Some((lowest, Self::recheck_of(word >> 18 & 0x7))),
                None => None,
            }
        } else {
            None
        };
        Some(Self(ReadingContext {
            after_idle: word >> 1 & 1 == 1,
            lead: Self::lead_of(word >> 2 & 0x7),
            lowest: Self::floor_of(word >> 8 & 0x1ff),
            recheck: Self::recheck_of(word >> 5 & 0x7),
            unconfirmed,
        }))
    }
}

/// The hooks' shared store: written on the UI thread, read once a second.
struct Probe {
    slots: Box<[Slot]>,
    /// The build in flight's planned refresh, before any replan.
    target_ns: AtomicU64,
    /// The stamp the build in flight samples at (F-449).
    sample_ns: AtomicU64,
    /// The cumulative node visits before the build in flight.
    visits_before: AtomicU64,
    /// The UI thread's cumulative allocations, as of its last hook.
    allocs_untagged: AtomicU64,
    allocs_own: AtomicU64,
    /// The pacer's probes so far, as of its newest reading (F-707).
    probes: AtomicU64,
    /// The pacer's rule-4 counts so far, as of its newest reading, in
    /// [`Lowest`]'s order: the trace's columns sum to these, but for gains
    /// on a reading with no lateness or past the slots' reach.
    rule4: [AtomicU64; 5],
    /// The newest lone tick a build applied, until the build's `after` hook
    /// takes it (`--lone`; the gallery's tick handler writes it).
    applied: Arc<AtomicU64>,
}

impl Probe {
    fn new() -> Self {
        Self {
            slots: (0..SLOTS).map(|_| Slot::default()).collect(),
            target_ns: AtomicU64::new(0),
            sample_ns: AtomicU64::new(0),
            visits_before: AtomicU64::new(0),
            allocs_untagged: AtomicU64::new(0),
            allocs_own: AtomicU64::new(0),
            probes: AtomicU64::new(0),
            rule4: std::array::from_fn(|_| AtomicU64::new(0)),
            applied: Arc::new(AtomicU64::new(0)),
        }
    }

    fn slot(&self, frame_id: u64) -> &Slot {
        &self.slots[(frame_id % SLOTS as u64) as usize]
    }

    /// Keep the UI thread's allocation counts (a per-thread read: no
    /// allocation, no lock).
    fn note_allocs(&self) {
        let now = Snapshot::now();
        self.allocs_untagged.store(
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
            untagged: self.allocs_untagged.load(Ordering::Relaxed),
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
            sample_ns: slot.sample_ns.load(Ordering::Relaxed),
            visited: slot.visited.load(Ordering::Relaxed),
            moved: slot.moved.load(Ordering::Relaxed),
            events: Events::unpack(slot.events.load(Ordering::Relaxed)),
            lowest: Lowest::unpack(slot.lowest.load(Ordering::Relaxed)),
            context: Context::unpack(slot.context.load(Ordering::Relaxed)),
            tick: lone::Tick::unpack(slot.tick.load(Ordering::Relaxed)),
        })
    }

    /// The slot of frame `frame_id`, if it still holds that frame.
    fn slot_of(&self, frame_id: u64) -> Option<&Slot> {
        let slot = self.slot(frame_id);
        (slot.frame_id.load(Ordering::Relaxed) == frame_id).then_some(slot)
    }
}

/// The window's frame hooks over `probe`: they store, and allocate nothing.
/// The move is stored before the frame's record is committed to the timings
/// ring, and the pacer's events before the amend that marks the record read;
/// both take the ring's lock after the store, so a scan that copies the
/// amended record also reads them.
fn hooks(probe: &Arc<Probe>) -> FrameProbe {
    let before = Arc::clone(probe);
    let after = Arc::clone(probe);
    let presented = Arc::clone(probe);
    let paced = Arc::clone(probe);
    let mut last = PaceCounts::default();
    FrameProbe {
        before: Box::new(move |_lease, _frame_id, target_ns, sample_ns, visits| {
            before.target_ns.store(target_ns, Ordering::Relaxed);
            before.sample_ns.store(sample_ns, Ordering::Relaxed);
            before
                .visits_before
                .store(visits.nodes_visited(), Ordering::Relaxed);
        }),
        after: Box::new(move |frame_id, visits, present| {
            let visited = visits
                .nodes_visited()
                .saturating_sub(after.visits_before.load(Ordering::Relaxed));
            let slot = after.slot(frame_id);
            slot.target_ns
                .store(after.target_ns.load(Ordering::Relaxed), Ordering::Relaxed);
            slot.sample_ns
                .store(after.sample_ns.load(Ordering::Relaxed), Ordering::Relaxed);
            slot.visited.store(visited, Ordering::Relaxed);
            slot.moved.store(false, Ordering::Relaxed);
            slot.events.store(0, Ordering::Relaxed);
            slot.lowest.store(0, Ordering::Relaxed);
            slot.context.store(0, Ordering::Relaxed);
            // The tick a build applied goes to the frame that shows it: one
            // that does not present leaves it for the next that does. The
            // UI thread alone writes it (the inbox's handler), so a load
            // and a store take it.
            let tick = if present {
                let word = after.applied.load(Ordering::Relaxed);
                if word != 0 {
                    after.applied.store(0, Ordering::Relaxed);
                }
                word
            } else {
                0
            };
            slot.tick.store(tick, Ordering::Relaxed);
            slot.frame_id.store(frame_id, Ordering::Release);
            after.note_allocs();
        }),
        presented: Some(Box::new(move |frame_id, replanned| {
            if let Some(slot) = presented.slot_of(frame_id) {
                slot.moved.store(replanned, Ordering::Relaxed);
            }
            presented.note_allocs();
        })),
        timings: None,
        paced: Some(Box::new(move |frame_id, reading, counts| {
            if let Some(slot) = paced.slot_of(frame_id) {
                let events = Events::between(&last, &counts);
                slot.events.store(events.pack(), Ordering::Relaxed);
                let lowest = Lowest::between(&last, &counts);
                slot.lowest.store(lowest.pack(), Ordering::Relaxed);
                let context = reading.map_or(0, |reading| Context(reading.context).pack());
                slot.context.store(context, Ordering::Relaxed);
            }
            last = counts;
            paced.probes.store(counts.probes, Ordering::Relaxed);
            for (total, count) in paced.rule4.iter().zip(Lowest::totals(&counts)) {
                total.store(count, Ordering::Relaxed);
            }
        })),
    }
}

/// A frame's build, as the hooks saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// The refresh its build planned, before any replan.
    target_ns: u64,
    /// The stamp its build sampled at (F-449): a paced frame's glass
    /// estimate before any replan; 0 where not known.
    sample_ns: u64,
    /// Nodes visited in its build.
    visited: u64,
    /// The pacer moved it after its build (rule 7).
    moved: bool,
    /// What the pacer's reading of it decided, and what the frames started
    /// since the reading before did ([`Events`]).
    events: Events,
    /// The pacer's rule-4 counts that reading moved ([`Lowest`]).
    lowest: Lowest,
    /// What the pacer read it with; `None` before its reading.
    context: Option<Context>,
    /// The lone tick its build applied (`--lone`).
    tick: Option<lone::Tick>,
}

/// The UI thread's allocation counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Allocs {
    /// In no region ([`AllocRegion::None`]): see [`UNTAGGED_NOTE`].
    untagged: u64,
    /// In [`AllocRegion::Own`].
    own: u64,
}

impl Allocs {
    const fn since(self, earlier: Self) -> Self {
        Self {
            untagged: self.untagged.saturating_sub(earlier.untagged),
            own: self.own.saturating_sub(earlier.own),
        }
    }
}

/// The window's counters, and the pacer's the hooks keep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    built: u64,
    shown: u64,
    replans: u64,
    /// The pacer's probes (F-707).
    probes: u64,
    /// The pacer's rule-4 counts ([`Probe::rule4`]).
    rule4: [u64; 5],
}

impl Counts {
    fn of(counts: &WindowCounts, probe: &Probe) -> Self {
        Self {
            built: counts.builds(),
            shown: counts.frames(),
            replans: counts.replans(),
            probes: probe.probes.load(Ordering::Relaxed),
            rule4: std::array::from_fn(|at| probe.rule4[at].load(Ordering::Relaxed)),
        }
    }

    fn since(self, earlier: Self) -> Self {
        Self {
            built: self.built.saturating_sub(earlier.built),
            shown: self.shown.saturating_sub(earlier.shown),
            replans: self.replans.saturating_sub(earlier.replans),
            probes: self.probes.saturating_sub(earlier.probes),
            rule4: std::array::from_fn(|at| self.rule4[at].saturating_sub(earlier.rule4[at])),
        }
    }
}

/// What the frame records folded so far show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tally {
    /// Records with the drawable's own presented time and a floor to judge
    /// them by ([`kui_frame::timings::PaceSample::judge_floor`]).
    timed: u64,
    /// Of those, late against their record's floor.
    late: u64,
    /// The floor of the newest judged frame.
    floor: Option<i64>,
    /// Changes of the floor between judged frames.
    floor_changes: u64,
    /// Records with the drawable's own presented time that the pacer did
    /// not read: not judged.
    unread: u64,
    /// Paced records with the drawable's own presented time and a glass
    /// estimate.
    glass_timed: u64,
    /// Of those, presented half a refresh or more from the estimate.
    glass_off: u64,
    /// Of those, frames not late whose estimate was still following a floor
    /// change: its offset after the target was not the frame's floor times
    /// the period (F-707).
    glass_slew: u64,
    /// Of those, frames not late whose estimate sat at their floor: the
    /// glass errors neither lateness nor a floor change explains (F-707).
    glass_x: u64,
    /// Judged frames late that the pacer did not move (rule 7, F-707).
    kept: u64,
    /// Of those, frames whose produce->present took under half a period: a
    /// call made in time that missed its latch (F-691 b).
    latch: u64,
    /// The longest acquire, `Published -> Acquired` (F-707).
    max_wait_ns: u64,
    /// Frames the pacer read, by refreshes after the target it read them
    /// against (its reading's `late`; [`LAND`] buckets, F-707).
    land: [u64; LAND],
    /// The newest native period seen.
    period_ns: u64,
    /// The longest `ProduceStart -> PresentCalled`.
    max_produce_ns: u64,
    /// The newest frame slot seen (`link_target - link_timestamp`: the
    /// display link's on an unpaced frame, the pacer's grid period on a
    /// paced one), when it is not the period; else 0.
    slot_ns: u64,
    /// Animation frames that visited no node ([`no_visit`]).
    no_visit: u64,
    /// Of those, timed and late.
    no_visit_late: u64,
    /// Back-to-back no-visit frames, by refreshes apart.
    gaps: [u64; GAPS],
}

/// Whether `rec` is an animation frame that visited no node, with no input
/// and no geometry change: an ambient's step, or a cue effect's particles
/// or a palette fade that no node's motion drives. The frame record does
/// not say which, so this cannot tell them apart. The scheduler's kind
/// (kui-host writes it into each record, F-671) rules out the rest: a
/// geometry change is a `Resize` frame, content demand a `Content` one.
/// A step that shares its frame with content demand (a retry's paint, an
/// exposure, a feed wake) is therefore not counted; it ends the run of
/// no-visit frames, so it records no false gap, but a late step beside it
/// goes unseen: a window check keeps the window quiet.
fn no_visit(rec: &FrameTimings, seen: Option<Seen>) -> bool {
    seen.is_some_and(|s| s.visited == 0)
        && rec.input_count == 0
        && rec.kind == Some(FrameKind::Animation)
}

/// What folding carries from one record to the next, across scans.
#[derive(Debug, Default, PartialEq, Eq)]
struct Carry {
    /// The last no-visit frame's presented time, while the records folded
    /// since are all no-visit frames.
    chain: Option<u64>,
    /// The floor of the last judged frame, to count its changes.
    floor: Option<i64>,
}

/// Refreshes from `earlier_ns` to `later_ns`, to the nearest.
const fn refreshes(earlier_ns: u64, later_ns: u64, period_ns: u64) -> u64 {
    if period_ns == 0 {
        return 0;
    }
    (later_ns.saturating_sub(earlier_ns) + period_ns / 2) / period_ns
}

/// One folded frame, as the trace writes it (F-707).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Frame {
    /// The refresh its build planned, before any move.
    target_ns: u64,
    /// Refreshes after `target_ns` it reached the glass; `None` untimed.
    depth: Option<i64>,
    /// The pacer's floor after its reading; `None` when not judged.
    floor: Option<i64>,
    /// Judged, and past its floor.
    late: bool,
    /// Refreshes after the (moved) target the pacer read it against.
    pace_late: Option<i64>,
    /// Its glass estimate after `target_ns`, as its build sampled it.
    offset_ns: Option<i64>,
    /// Refreshes from its estimate to the glass; `None` without one.
    glass_err: Option<i64>,
    /// Of a glass error on time, whether the estimate followed a floor
    /// change (`slew`) or sat at its floor (`x`); `None` for any other frame.
    slew: Option<bool>,
    /// The acquire's wait, `Published -> Acquired`.
    wait_ns: Option<u64>,
    /// Its (moved) target less its present call's return.
    lead_ns: Option<i64>,
    /// `ProduceStart -> PresentCalled`.
    produce_ns: Option<u64>,
    /// An animation frame that visited no node ([`no_visit`]).
    no_visit: bool,
}

/// `later - earlier`, signed.
fn signed_gap(earlier: u64, later: u64) -> i64 {
    i64::try_from(i128::from(later) - i128::from(earlier)).unwrap_or(i64::MAX)
}

/// Where frame `rec`, built as `seen`, sampled (F-449): the stamp its build
/// sampled at, where the hooks kept it (a moved frame's record carries its
/// moved estimate), on a paced frame; with the target its build planned, so
/// the two give the estimate's offset after that target. A record's own
/// target and estimate move together, so their offset is the build's too.
fn sampled(rec: &FrameTimings, seen: Option<Seen>) -> (u64, u64) {
    match seen {
        Some(seen) if rec.glass_ns > 0 && seen.sample_ns > 0 => (seen.target_ns, seen.sample_ns),
        _ => (rec.link_target, rec.glass_ns),
    }
}

impl Tally {
    /// Fold record `rec`, built as `seen`, after the records `carry` was
    /// carried over; what was read of it, for the trace.
    fn fold(&mut self, rec: &FrameTimings, seen: Option<Seen>, carry: &mut Carry) -> Frame {
        let period = rec.native_period_ns;
        if period > 0 {
            self.period_ns = period;
        }
        if period > 0 && rec.link_timestamp > 0 && rec.link_target > rec.link_timestamp {
            let slot = rec.link_target - rec.link_timestamp;
            self.slot_ns = if slot.abs_diff(period) > period / 8 {
                slot
            } else {
                0
            };
        }
        let produce_ns = rec.span_ns(FrameStage::ProduceStart, FrameStage::PresentCalled);
        self.max_produce_ns = self.max_produce_ns.max(produce_ns.unwrap_or(0));
        let wait_ns = rec.span_ns(FrameStage::Published, FrameStage::Acquired);
        self.max_wait_ns = self.max_wait_ns.max(wait_ns.unwrap_or(0));
        let timed = rec.outcome == FrameOutcome::Submitted
            && rec.presented_source == PresentedSource::DrawablePresentedTime
            && rec.presented_ns > 0;
        let target = seen.map_or(rec.link_target, |s| s.target_ns);
        let depth = timed
            .then(|| refreshes_after_target(rec.presented_ns, target, period))
            .flatten();
        // Judged against the pacer's floor after its reading of this frame
        // (F-451); a frame the pacer did not read is not judged.
        let floor = rec.pace.judge_floor().map(i64::from);
        let judged = depth.zip(floor);
        self.unread += u64::from(depth.is_some() && judged.is_none());
        if let Some((_, floor)) = judged {
            self.floor_changes += u64::from(carry.floor.is_some_and(|last| last != floor));
            carry.floor = Some(floor);
            self.floor = Some(floor);
        }
        let late = judged.is_some_and(|(depth, floor)| depth > floor);
        self.timed += u64::from(judged.is_some());
        self.late += u64::from(late);
        // A latch miss (F-691 b): late, not moved, called in time.
        let moved = seen.is_some_and(|s| s.moved);
        self.kept += u64::from(late && !moved);
        self.latch +=
            u64::from(late && !moved && produce_ns.is_some_and(|produce| produce < period / 2));
        let pace_late = match rec.pace {
            PaceSample::Read { late, .. } => Some(i64::from(late)),
            PaceSample::Unpaced | PaceSample::Unread => None,
        };
        if let Some(landed) = pace_late {
            self.land[usize::try_from(landed).unwrap_or(0).min(LAND - 1)] += 1;
        }
        let (glass_err, offset_ns, slew) = self.fold_glass(rec, seen, late, floor, timed);
        let no_visit = no_visit(rec, seen);
        let frame = Frame {
            target_ns: target,
            depth,
            floor: judged.map(|(_, floor)| floor),
            late,
            pace_late,
            offset_ns,
            glass_err,
            slew,
            wait_ns,
            lead_ns: rec
                .stamp(FrameStage::PresentCalled)
                .map(|called| signed_gap(called, rec.link_target)),
            produce_ns,
            no_visit,
        };
        if !no_visit {
            carry.chain = None;
            return frame;
        }
        self.no_visit += 1;
        self.no_visit_late += u64::from(late);
        if !timed {
            carry.chain = None;
            return frame;
        }
        if let Some(earlier) = carry.chain {
            let gap = refreshes(earlier, rec.presented_ns, period) as usize;
            self.gaps[gap.min(GAPS - 1)] += 1;
        }
        carry.chain = Some(rec.presented_ns);
        frame
    }

    /// How far the frame's sample time was from its glass (F-449), on a
    /// paced frame, and of a glass error on time, whether its estimate was
    /// following a floor change (`slew`) or sat at its floor (`x`, F-707).
    /// Its glass error, its estimate's offset, and of an error on time,
    /// whether it is slew.
    fn fold_glass(
        &mut self,
        rec: &FrameTimings,
        seen: Option<Seen>,
        late: bool,
        floor: Option<i64>,
        timed: bool,
    ) -> (Option<i64>, Option<i64>, Option<bool>) {
        let period = rec.native_period_ns;
        let (target, sample) = sampled(rec, seen);
        let glass_err = timed
            .then(|| refreshes_after_target(rec.presented_ns, sample, period))
            .flatten();
        let offset_ns = (rec.glass_ns > 0 && sample > 0).then(|| signed_gap(target, sample));
        self.glass_timed += u64::from(glass_err.is_some());
        let off = glass_err.is_some_and(|err| err != 0);
        self.glass_off += u64::from(off);
        if !off || late {
            return (glass_err, offset_ns, None);
        }
        let Some((offset, floor)) = offset_ns.zip(floor) else {
            return (glass_err, offset_ns, None);
        };
        let at_floor = i128::from(floor) * i128::from(period);
        let slew = (i128::from(offset) - at_floor).unsigned_abs() >= u128::from(period / SLEW_DIV);
        self.glass_slew += u64::from(slew);
        self.glass_x += u64::from(!slew);
        (glass_err, offset_ns, Some(slew))
    }

    fn merge(&mut self, other: &Self) {
        self.timed += other.timed;
        self.late += other.late;
        if other.floor.is_some() {
            self.floor = other.floor;
        }
        self.floor_changes += other.floor_changes;
        self.unread += other.unread;
        self.glass_timed += other.glass_timed;
        self.glass_off += other.glass_off;
        self.glass_slew += other.glass_slew;
        self.glass_x += other.glass_x;
        self.kept += other.kept;
        self.latch += other.latch;
        self.max_wait_ns = self.max_wait_ns.max(other.max_wait_ns);
        for (land, more) in self.land.iter_mut().zip(other.land) {
            *land += more;
        }
        if other.period_ns > 0 {
            self.period_ns = other.period_ns;
            self.slot_ns = other.slot_ns;
        }
        self.max_produce_ns = self.max_produce_ns.max(other.max_produce_ns);
        self.no_visit += other.no_visit;
        self.no_visit_late += other.no_visit_late;
        for (gap, more) in self.gaps.iter_mut().zip(other.gaps) {
            *gap += more;
        }
    }

    /// Back-to-back no-visit frames more than one refresh apart: in a
    /// drift-only window, each a step that missed the refresh after the one
    /// before (the gallery's drift steps every refresh).
    fn missed(&self) -> u64 {
        self.gaps[2..].iter().sum()
    }
}

/// `ns` in milliseconds.
fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// The line's shared middle: period, lateness, replans, produce time,
/// no-visit frames.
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
        if tally.slot_ns > 0 {
            let _ = write!(out, " slot {:.3} ms", ms(tally.slot_ns));
        }
    }
    let _ = write!(out, " | late {} of {} floor ", tally.late, tally.timed);
    match tally.floor {
        Some(floor) => {
            let _ = write!(out, "{floor}");
        }
        None => out.push('?'),
    }
    let _ = write!(
        out,
        " changes {} unread {} | glass err {} of {} slew {} x {}",
        tally.floor_changes,
        tally.unread,
        tally.glass_off,
        tally.glass_timed,
        tally.glass_slew,
        tally.glass_x
    );
    let _ = write!(
        out,
        " | replans {} kept {} probes {} latch {} | max produce->present {:.2} ms wait {:.2} ms \
         | land",
        counts.replans,
        tally.kept,
        counts.probes,
        tally.latch,
        ms(tally.max_produce_ns),
        ms(tally.max_wait_ns),
    );
    buckets(out, &tally.land);
    let _ = write!(
        out,
        " | no-visit {} late {} gaps",
        tally.no_visit, tally.no_visit_late,
    );
    buckets(out, &tally.gaps);
}

/// ` 1:118 2:1`: each bucket holding any, the last one `N+`; ` -` when none
/// does.
fn buckets(out: &mut String, counts: &[u64]) {
    let mut any = false;
    for (at, &n) in counts.iter().enumerate().filter(|&(_, &n)| n > 0) {
        any = true;
        let plus = if at == counts.len() - 1 { "+" } else { "" };
        let _ = write!(out, " {at}{plus}:{n}");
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
    let _ = write!(
        out,
        " | allocs untagged {} own {}",
        allocs.untagged, allocs.own
    );
    out
}

/// The line for what a tick folded after the frames stopped: the records
/// the last busy tick held back, and the last frame's allocations.
fn tail_line(at: Duration, counts: Counts, tally: &Tally, allocs: Allocs) -> String {
    let mut out = format!(
        "motion_gallery: {:.1} s | after the last frame",
        at.as_secs_f64()
    );
    body(&mut out, counts, tally);
    let _ = write!(
        out,
        " | allocs untagged {} own {}",
        allocs.untagged, allocs.own
    );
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
    let _ = write!(
        out,
        " | allocs since start untagged {} own {}",
        allocs.untagged, allocs.own
    );
    let [restores, confirms, held, dropped, checks] = counts.rule4;
    let _ = write!(
        out,
        " | rule 4 restores {restores} confirms {confirms} shallow held {held} dropped {dropped} \
         checks dropped {checks}"
    );
    out
}

/// The frame records not yet folded, and what folding them needs.
struct Folder {
    probe: Arc<Probe>,
    /// The ring's copy, reused.
    records: Vec<FrameTimings>,
    /// The lowest frame id not yet folded.
    next: u64,
    /// The ring's commits as of the last scan.
    committed: u64,
    /// The records the last scan held back.
    held: usize,
    /// What the folded records carry to the next ([`Tally::fold`]).
    carry: Carry,
    /// The per-frame trace, when [`TRACE_ENV`] names a file (F-707).
    trace: Option<Trace>,
}

impl Folder {
    fn new(probe: Arc<Probe>) -> Self {
        Self {
            probe,
            records: Vec::with_capacity(RING),
            next: 0,
            committed: 0,
            held: 0,
            carry: Carry::default(),
            trace: None,
        }
    }

    /// Fold the records of `ring` not yet folded into `tally`: all of them
    /// when `all`, else up to the first still waiting for its presented
    /// time. The records folded.
    ///
    /// It copies the records committed since the last scan, those it held
    /// back, and [`HOLD`] more for commits landing between its two reads of
    /// the ring, so it holds the ring's lock, which the UI thread takes
    /// every frame, for about one second's records. When more than that
    /// landed, the copy does not reach back to a folded record, and it
    /// copies the whole ring. Records the ring overwrote before they were
    /// folded break the gap chain, so a hole never reads as a late step.
    fn scan(&mut self, ring: &FrameTimingsRing, tally: &mut Tally, all: bool) -> usize {
        let committed = ring.total_committed();
        self.scan_from(ring, committed, tally, all)
    }

    /// [`Self::scan`], with the ring's commits read as `committed` (more
    /// may have landed since).
    fn scan_from(
        &mut self,
        ring: &FrameTimingsRing,
        committed: u64,
        tally: &mut Tally,
        all: bool,
    ) -> usize {
        let fresh = usize::try_from(committed.saturating_sub(self.committed)).unwrap_or(RING);
        self.committed = committed;
        self.records.clear();
        let want = fresh
            .saturating_add(self.held)
            .saturating_add(HOLD as usize)
            .min(RING);
        ring.latest(want, &mut self.records);
        let unreached = |records: &[FrameTimings], next: u64| {
            next > 0 && records.first().is_some_and(|rec| rec.frame_id >= next)
        };
        if self.records.len() == want && want < RING && unreached(&self.records, self.next) {
            self.records.clear();
            ring.latest(RING, &mut self.records);
        }
        if unreached(&self.records, self.next + 1) {
            self.carry.chain = None;
        }
        let newest = self.records.last().map_or(0, |rec| rec.frame_id);
        let (mut folded, mut held) = (0, 0);
        for (at, rec) in self.records.iter().enumerate() {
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
                held = self.records.len() - at;
                break;
            }
            let seen = self.probe.seen(rec.frame_id);
            let frame = tally.fold(rec, seen, &mut self.carry);
            if let Some(trace) = &mut self.trace {
                trace.row(rec, seen, &frame);
            }
            self.next = rec.frame_id + 1;
            folded += 1;
        }
        self.held = held;
        if folded > 0
            && let Some(trace) = &mut self.trace
        {
            trace.flush();
        }
        folded
    }
}

/// The per-frame trace (F-707): a CSV row for each folded record, written
/// on the reader thread when [`TRACE_ENV`] names a file. Times are in
/// milliseconds from the readout's 0, the `clock` line's.
struct Trace {
    out: std::io::BufWriter<Box<dyn std::io::Write + Send>>,
    /// The readout's 0, as a stamp.
    zero_ns: u64,
    /// A write failed: the trace stops, and says so once.
    failed: bool,
    /// The legs of the arm the lone ticks run in, to name a tick's leg:
    /// the long leg's, which hold the control arms' first leg too.
    legs: &'static [lone::Leg],
}

impl Trace {
    /// A trace into `out`, its header written, counting from `zero_ns`.
    fn new(out: Box<dyn std::io::Write + Send>, zero_ns: u64) -> Self {
        let mut trace = Self {
            out: std::io::BufWriter::new(out),
            zero_ns,
            failed: false,
            legs: lone::LEG,
        };
        trace.write(format_args!("{TRACE_HEADER}\n"));
        trace
    }

    fn write(&mut self, row: fmt::Arguments<'_>) {
        use std::io::Write as _;
        if !self.failed && self.out.write_fmt(row).is_err() {
            self.failed = true;
            eprintln!("motion_gallery: the trace stopped: a write failed");
        }
    }

    fn flush(&mut self) {
        use std::io::Write as _;
        if !self.failed && self.out.flush().is_err() {
            self.failed = true;
            eprintln!("motion_gallery: the trace stopped: a write failed");
        }
    }

    /// `stamp_ns` in ms from the readout's 0.
    fn at_ms(&self, stamp_ns: u64) -> f64 {
        signed_gap(self.zero_ns, stamp_ns) as f64 / 1e6
    }

    /// Record `rec`'s row, built as `seen`, read as `frame` (the header,
    /// [`TRACE_HEADER`], names the columns; an empty field is not known).
    fn row(&mut self, rec: &FrameTimings, seen: Option<Seen>, frame: &Frame) {
        // The pacer's events are known for a frame whose build was seen and
        // that the pacer read.
        let events = seen.filter(|_| frame.pace_late.is_some()).map(|s| s.events);
        let event = |field: fn(Events) -> u8| Opt(events.map(field));
        let presented = frame.depth.map(|_| self.at_ms(rec.presented_ns));
        let target = self.at_ms(frame.target_ns);
        let us = |ns: Option<i64>| Fixed(ns.map(|ns| ns as f64 / 1e3), 1);
        let unsigned = |ns: Option<u64>| us(ns.map(|ns| i64::try_from(ns).unwrap_or(i64::MAX)));
        let lowest = seen.filter(|_| frame.pace_late.is_some()).map(|s| s.lowest);
        let gain = |field: fn(Lowest) -> u8| Opt(lowest.map(field));
        let context = seen.and_then(|s| s.context).map(|c| c.0);
        let tick = seen.and_then(|s| s.tick);
        let legs = self.legs;
        let leg = tick.and_then(|t| legs.get(usize::from(t.leg)).map(|leg| leg.name()));
        // A tick's time is on the readout's clock already.
        let tick_ms = tick.map(|t| t.at.as_secs_f64() * 1e3);
        let unconfirmed = context.and_then(|c| c.unconfirmed);
        self.write(format_args!(
            "{},{},{target:.3},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:?},{},\
             {},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            rec.frame_id,
            Fixed(presented, 3),
            Opt(frame.depth),
            Opt(frame.floor),
            Opt(frame.floor.map(|_| u8::from(frame.late))),
            Opt(frame.pace_late),
            us(frame.offset_ns),
            Opt(frame.glass_err),
            Opt(frame.slew.map(u8::from)),
            Opt(seen.map(|s| u8::from(s.moved))),
            event(|e| e.skip),
            event(|e| e.probe),
            event(|e| e.rise),
            event(|e| e.check),
            event(|e| e.wake),
            event(|e| e.held),
            event(|e| e.overrun),
            event(|e| e.drop),
            unsigned(frame.wait_ns),
            us(frame.lead_ns),
            unsigned(frame.produce_ns),
            rec.kind.map_or(Kind::Unknown, Kind::Known),
            u8::from(frame.no_visit),
            Opt(tick.map(|t| t.seq)),
            Opt(leg),
            Fixed(tick_ms, 3),
            Opt(context.map(|c| u8::from(c.after_idle))),
            Opt(context.map(|c| lead_name(c.lead))),
            Opt(context.and_then(|c| c.lowest)),
            Context::recheck_name(context.and_then(|c| c.recheck)),
            Opt(unconfirmed.map(|(stood_for, _)| stood_for)),
            Context::recheck_name(unconfirmed.and_then(|(_, recheck)| recheck)),
            gain(|l| l.restore),
            gain(|l| l.confirm),
            gain(|l| l.shallow_held),
            gain(|l| l.shallow_dropped),
            gain(|l| l.check_dropped),
        ));
    }
}

/// A lead's cause in the trace.
const fn lead_name(lead: LeadCause) -> &'static str {
    match lead {
        LeadCause::Warm => "warm",
        LeadCause::AfterIdle => "after-idle",
        LeadCause::Unwarmed => "unwarmed",
        LeadCause::Recheck => "recheck",
        LeadCause::Check => "check",
        LeadCause::KeepAlive => "keep-alive",
    }
}

/// A trace field: its value, or nothing.
struct Opt<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for Opt<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => Ok(()),
        }
    }
}

/// A trace field with a fixed number of decimals (`.1`): its value, or
/// nothing.
struct Fixed(Option<f64>, usize);

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(value) => write!(f, "{value:.*}", self.1),
            None => Ok(()),
        }
    }
}

/// A trace's frame kind: the scheduler's (`Animation`, `Input`, ...), or
/// nothing for a record no step wrote.
enum Kind {
    Known(FrameKind),
    Unknown,
}

impl fmt::Debug for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(kind) => kind.fmt(f),
            Self::Unknown => Ok(()),
        }
    }
}

/// The reader thread: folds the frame records and prints the lines.
struct Readout {
    counts: Arc<WindowCounts>,
    timings: Arc<WindowTimings>,
    stop: Arc<AtomicBool>,
    folder: Folder,
    /// The window's state and the tour's (F-690).
    watch: Arc<Watch>,
    /// The readout's 0: every line's time counts from it.
    opened: Instant,
}

/// The readout's `clock` line: its 0, `opened`, in Unix time, so a line can
/// be matched to samples taken outside the gallery.
fn clock_line(opened: Instant) -> String {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(opened.elapsed());
    format!(
        "motion_gallery: clock 0.0 s = unix {:.3} s",
        unix.as_secs_f64()
    )
}

/// `line` with the window field appended: the watch's state and the tour's
/// as they are now, and `changed`, the state's changes since the line
/// before.
fn with_window(mut line: String, watch: &Watch, changed: u64) -> String {
    tour::field(&mut line, watch.state(), changed, watch.tour());
    line
}

impl Readout {
    fn run(mut self) {
        let opened = self.opened;
        println!("{}", clock_line(opened));
        if let Some(path) = std::env::var_os(TRACE_ENV) {
            let path = std::path::PathBuf::from(path);
            match std::fs::File::create(&path) {
                Ok(file) => {
                    println!("trace: one row a frame to {}", path.display());
                    let zero_ns = kui_frame::timings::stamp_ns(opened);
                    self.folder.trace = Some(Trace::new(Box::new(file), zero_ns));
                }
                Err(error) => println!("trace: none ({}: {error})", path.display()),
            }
        }
        let mut seen_changes = self.watch.changes();
        let first = Counts::of(&self.counts, &self.folder.probe);
        let first_allocs = self.folder.probe.allocs();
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
            let counts = Counts::of(&self.counts, &self.folder.probe);
            let moved = counts.since(last);
            last = counts;
            let busy = moved.built > 0 || moved.shown > 0;
            let mut second = Tally::default();
            let folded = self
                .folder
                .scan(self.timings.ring(), &mut second, !busy || stopping);
            total.merge(&second);
            let now_allocs = self.folder.probe.allocs();
            let allocated = now_allocs.since(allocs);
            allocs = now_allocs;
            // A tick after the frames stop still folds the records the last
            // busy tick held back, and the last frame's allocations.
            // A second that prints nothing (a hidden window builds no
            // frame) keeps its changes for the next line that prints.
            let now_changes = self.watch.changes();
            let mut show = |text: String| {
                let changed = now_changes.saturating_sub(seen_changes);
                seen_changes = now_changes;
                println!("{}", with_window(text, &self.watch, changed));
            };
            if busy {
                show(line(opened.elapsed(), moved, &second, allocated));
            } else if folded > 0 || allocated != Allocs::default() {
                show(tail_line(opened.elapsed(), moved, &second, allocated));
            }
            if busy {
                idle = false;
            } else if !idle {
                idle = true;
                show(idle_line(opened.elapsed()));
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

/// The command line's usage.
const USAGE: &str = "usage: motion_gallery [--ambients] [--tour] | --lone | --lone-leg";

/// What the command line asks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Args {
    /// `--ambients`: `Run ambients` is on as the window opens.
    ambients: bool,
    /// `--tour`: the gallery moves its own window across the displays, into
    /// full screen and out, then closes it (F-690, `tour.rs`).
    tour: bool,
    /// `--lone` or `--lone-leg`: lone ticks on the lone tour (`lone.rs`);
    /// with `--lone-leg`, `Some(true)`: F-807's leg too.
    lone: Option<bool>,
}

/// Parse the command line (the program's name left out). A `-psn_`
/// argument, which an old LaunchServices launch can add, is skipped. The
/// lone ticks run their own tour on a still window: `--lone` and
/// `--lone-leg` go with neither `--tour` nor `--ambients`, nor each other.
fn parse_args<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Args, String> {
    let mut parsed = Args::default();
    for arg in args {
        match arg {
            "--ambients" => parsed.ambients = true,
            "--tour" => parsed.tour = true,
            "--lone" | "--lone-leg" if parsed.lone.is_some() => {
                return Err("one of `--lone` and `--lone-leg`".to_owned());
            }
            "--lone" => parsed.lone = Some(false),
            "--lone-leg" => parsed.lone = Some(true),
            psn if psn.starts_with("-psn_") => {}
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if parsed.lone.is_some() && (parsed.tour || parsed.ambients) {
        return Err("the lone ticks run their own tour on a still window".to_owned());
    }
    Ok(parsed)
}

/// What the lone ticks' thread shares with the gallery's others.
struct Ticking {
    watch: Arc<Watch>,
    stop: Arc<AtomicBool>,
    /// The readout's clock's 0.
    opened: Instant,
    /// Where the thread's handle goes, to be joined at the end.
    side: mpsc::Sender<thread::JoinHandle<()>>,
    /// Set when the tour had no arm: the run read nothing.
    failed: Arc<AtomicBool>,
}

impl Ticking {
    /// The lone ticks' wiring (`--lone`, `--lone-leg` when `leg`): the
    /// window's inbox, which a frame's hooks read the applied tick of
    /// through `applied`; the tick thread; and the tour's planner, with the
    /// channel its arms reach the tick thread on.
    fn wire(
        self,
        cx: &mut SetupCx<'_>,
        leg: bool,
        applied: Arc<AtomicU64>,
    ) -> (gallery::Lone, tour::Planner, mpsc::Sender<Vec<tour::Arm>>) {
        let (inbox, ticks) = Inbox::new(cx.changes(), 8, Tail(gallery::keep_newest));
        let (arms_tx, arms_rx) = mpsc::channel();
        let deliver = move |word| {
            let seq = lone::Tick::unpack(word).map_or(0, |tick| u64::from(tick.seq));
            ticks.try_push(gallery::LoneTick { seq, word }).is_ok()
        };
        let (watch, stop, failed) = (self.watch, self.stop, self.failed);
        match lone::spawn_ticks(watch, stop, self.opened, arms_rx, failed, deliver) {
            Ok(handle) => {
                let _ = self.side.send(handle);
            }
            Err(error) => eprintln!("motion_gallery: no lone ticks ({error})"),
        }
        let planner: tour::Planner = if leg { lone::plan_leg } else { lone::plan };
        (gallery::Lone { inbox, applied }, planner, arms_tx)
    }
}

/// The run's first lines: the build's features, and what the run does.
fn banner(args: &Args) {
    let testing =
        kui_app::TESTING_ENABLED || kui_render::TESTING_ENABLED || kui_host::TESTING_ENABLED;
    println!(
        "build config: kui-app/metrics={}, kui-core/mutants={}, testing={}",
        kui_app::METRICS_ENABLED,
        kui_core::MUTANTS_ENABLED,
        testing,
    );
    println!("{UNTAGGED_NOTE}");
    println!(
        "ambients: {}",
        if args.ambients {
            "on at open (--ambients)"
        } else {
            "off at open"
        }
    );
    println!(
        "tour: {}",
        match (args.tour, args.lone) {
            (true, _) => {
                "on (--tour): every display, full screen in and out, half off a free edge, \
                 then close"
            }
            (false, Some(false)) => "lone (--lone): every display windowed, 1 Hz ticks, then close",
            (false, Some(true)) => {
                "lone (--lone-leg): every display windowed, 1 Hz ticks, F-807's leg on the \
                 fastest fixed-rate display, then close"
            }
            (false, None) => "off",
        }
    );
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(raw.iter().map(String::as_str)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("motion_gallery: {error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    banner(&args);
    let fonts = Arc::new(
        kui_text::FontLibraryBuilder::default()
            .system_fonts(kui_text::SystemFonts::Curated)
            .build(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let lone_failed = Arc::new(AtomicBool::new(false));
    let tour_failed = Arc::clone(&lone_failed);
    let reader_stop = Arc::clone(&stop);
    let (handle_tx, handle_rx) = mpsc::channel();
    let (side_tx, side_rx) = mpsc::channel();
    let opened = run(gallery::options(fonts), move |cx: &mut SetupCx<'_>| {
        let probe = Arc::new(Probe::new());
        cx.set_frame_probe(hooks(&probe));
        let applied = Arc::clone(&probe.applied);
        let watch = Arc::new(Watch::default());
        let opened = Instant::now();
        let readout = Readout {
            counts: cx.counts(),
            timings: cx.attach_timings(RING),
            stop: Arc::clone(&reader_stop),
            folder: Folder::new(probe),
            watch: Arc::clone(&watch),
            opened,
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
        let title = gallery::TITLE;
        match tour::spawn_watch(title, Arc::clone(&watch), Arc::clone(&reader_stop)) {
            Ok(handle) => {
                let _ = side_tx.send(handle);
            }
            Err(error) => eprintln!("motion_gallery: no window watch ({error})"),
        }
        let mut lone = None;
        if args.tour || args.lone.is_some() {
            let (planner, arms_tx): (tour::Planner, _) = match args.lone {
                None => (tour::standard, None),
                Some(leg) => {
                    let ticks = Ticking {
                        watch: Arc::clone(&watch),
                        stop: Arc::clone(&reader_stop),
                        opened,
                        side: side_tx.clone(),
                        failed: Arc::clone(&lone_failed),
                    };
                    let (wired, planner, arms_tx) = ticks.wire(cx, leg, applied);
                    lone = Some(wired);
                    (planner, Some(arms_tx))
                }
            };
            let stop = Arc::clone(&reader_stop);
            match tour::spawn_tour(title, watch, stop, opened, planner, arms_tx) {
                Ok(handle) => {
                    let _ = side_tx.send(handle);
                }
                Err(error) => eprintln!("motion_gallery: no tour ({error})"),
            }
        }
        gallery::root(cx, args.ambients, lone)
    });
    stop.store(true, Ordering::Release);
    for handle in side_rx.try_iter() {
        handle.thread().unpark();
        let _ = handle.join();
    }
    if let Ok(handle) = handle_rx.try_recv() {
        handle.thread().unpark();
        let _ = handle.join();
    }
    match opened {
        Ok(()) if tour_failed.load(Ordering::Acquire) => {
            eprintln!("motion_gallery: the lone tour had no arm; nothing to read");
            ExitCode::from(3)
        }
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("motion_gallery: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use kui_core::anim::{MotionMode, Spring};
    use kui_core::inbox::{Inbox, InboxTx, Tail};
    use kui_core::input::{
        Button as PointerButton, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    };
    use kui_core::node::NodeId;
    use kui_core::phase::{Action, BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, Phases};
    use kui_counters::alloc::Snapshot;
    use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, PaceSample, PresentedSource};
    use kui_frame::{FrameKind, LeadCause, PaceCounts, PaceReading, ReadingContext, RecheckState};
    use kui_records::{DeltaCapacity, EmitterKind, EmitterRec, FrameDelta, PresentTime, RowIndex};
    use kui_text::FontLibraryBuilder;
    use kui_widgets::{ButtonBody, CueWatch, OnToggle, ToggleBody};

    use super::gallery::{
        APP_BURST, Catalog, GalleryState, LaneBody, LaneKind, Lone, LoneTick, SPAN, SendLanes,
        SetFeel, SetMotion, keep_newest,
    };
    use super::lone;
    use super::tour::{Place, TourStatus, Watch, WindowState};
    use super::{
        Allocs, Args, Carry, Context, Counts, Events, Folder, FrameTimingsRing, GAPS, HOLD, LAND,
        Lowest, Probe, Seen, TRACE_HEADER, Tally, Trace, clock_line, hooks, line, parse_args,
        summary, tail_line, with_window,
    };

    /// A 120 Hz refresh.
    const TICK_NS: u64 = 8_333_333;
    /// kui-core's `FIRST_FRAME_LEAD` (`anim.rs`): a one-shot staged before
    /// a sampled frame starts this long before the frame's sample time.
    const LEAD: Duration = Duration::from_nanos(8_333_333);
    const SCALE: f32 = 2.0;

    /// The gallery, mounted headless at 1280 x 800 points, one frame a tick.
    struct Rig {
        phases: Phases,
        delta: FrameDelta,
        t0: Instant,
        /// The next frame's tick.
        tick: u64,
        catalog: Catalog,
        /// The lone ticks' inbox, with `--lone`.
        ticks: Option<InboxTx<LoneTick, Tail<LoneTick>>>,
        /// The newest applied tick's word, with `--lone`.
        applied: Arc<AtomicU64>,
    }

    impl Rig {
        fn new() -> Self {
            Self::opened(false)
        }

        /// As `gallery::root` with `ambients` (`--ambients`), but for
        /// following the OS scheme.
        fn opened(ambients: bool) -> Self {
            Self::with(ambients, false)
        }

        /// As `gallery::root` with `--lone`.
        fn lone() -> Self {
            Self::with(false, true)
        }

        fn with(ambients: bool, lone: bool) -> Self {
            let fonts = Arc::new(FontLibraryBuilder::default().build());
            let mut unrooted = Phases::unrooted(super::gallery::config(fonts), || {}, |_| {});
            unrooted.set_viewport(2_560, 1_600, SCALE);
            let catalog = Catalog::install(&mut unrooted.lease());
            let applied = Arc::new(AtomicU64::new(0));
            let (wiring, ticks) = if lone {
                let (inbox, ticks) = Inbox::new(unrooted.lease().changes(), 8, Tail(keep_newest));
                let applied = Arc::clone(&applied);
                (Some(Lone { inbox, applied }), Some(ticks))
            } else {
                (None, None)
            };
            let root = super::gallery::opened(&mut unrooted.lease(), catalog, ambients, wiring);
            let phases = unrooted.root(root);
            let mut rig = Self {
                phases,
                delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
                t0: Instant::now(),
                tick: 0,
                catalog,
                ticks,
                applied,
            };
            rig.frame();
            rig
        }

        fn at(&self, tick: u64) -> Instant {
            self.t0 + Duration::from_nanos(tick * TICK_NS)
        }

        /// The next frame's sample time.
        fn now(&self) -> Instant {
            self.at(self.tick)
        }

        /// One frame at the next tick (the first one full).
        fn frame(&mut self) {
            self.delta.reset();
            self.delta.target = PresentTime {
                host_ns: 1_000_000_000 + self.tick * TICK_NS,
            };
            let at = self.now();
            let _ = self
                .phases
                .frame_sampled(self.tick == 0, at, &mut self.delta);
            self.tick += 1;
        }

        fn frames(&mut self, n: u64) {
            for _ in 0..n {
                self.frame();
            }
        }

        /// The nodes whose body is a `B`, in preorder.
        fn nodes<B: Body>(&self) -> Vec<NodeId> {
            let mut out = Vec::new();
            let mut stack = vec![self.phases.root()];
            while let Some(id) = stack.pop() {
                if self.phases.body::<B>(id).is_some() {
                    out.push(id);
                }
                if let Some(children) = self.phases.nodes().children(id) {
                    let mut kids: Vec<_> = children.into_iter().collect();
                    kids.reverse();
                    stack.extend(kids);
                }
            }
            out
        }

        /// The one node whose body is a `B`.
        fn only<B: Body>(&self) -> NodeId {
            let nodes = self.nodes::<B>();
            assert_eq!(nodes.len(), 1, "one {}", std::any::type_name::<B>());
            nodes[0]
        }

        /// Press and release `node` at its centre, then move the pointer
        /// off every control, before the next frame.
        fn click(&mut self, node: NodeId) {
            let r = self.phases.abs_rect(node).expect("mounted");
            let at = Point::new(r[0] + 0.5 * r[2], r[1] + 0.5 * r[3]);
            let stamp = Stamp::at(self.now());
            let mut pending = Pending::default();
            pending.push(Input::Down {
                button: PointerButton::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            });
            pending.push(Input::Up {
                button: PointerButton::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            });
            pending.push(Input::Move {
                at: Point::new(4.0, 4.0),
                stamp,
            });
            let now = self.now();
            self.phases.dispatch(&mut pending, now);
        }

        fn lane(&self, node: NodeId) -> &LaneBody {
            self.phases.body::<LaneBody>(node).expect("a lane")
        }

        fn value(&self, node: NodeId) -> f32 {
            self.lane(node).value()
        }

        /// Nothing waits for a frame, now or at any later time.
        fn idle(&self) -> bool {
            !self.phases.wants_frame() && self.phases.next_anim_deadline(self.now()).is_none()
        }

        /// The overlay band's records the last frame published.
        fn band(&self) -> Vec<EmitterRec> {
            let Some(id) = self.phases.band_segment_id() else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for segment in self.delta.segments().iter().filter(|s| s.id == id) {
                for run in self.delta.runs_of(segment) {
                    if let Some(records) = self.delta.run_records::<EmitterRec>(run) {
                        out.extend_from_slice(records);
                    }
                }
            }
            out
        }

        fn row_of(&self, node: NodeId) -> Option<u32> {
            self.phases
                .origin_row(node)
                .and_then(|p| RowIndex::new(p.index()).ok())
                .map(RowIndex::get)
        }

        fn set_motion(&mut self, mode: MotionMode) {
            let key = SetMotion {
                themes: self.catalog.themes,
                state: self.catalog.state,
                mode,
            };
            key.toggle(&mut self.phases.lease());
        }

        /// As the toggle (`--ambients` at open is [`Rig::opened`]).
        fn set_ambients(&mut self, on: bool) {
            self.catalog.run_ambients(&mut self.phases.lease(), on);
        }

        /// The lanes: six curves, three springs, the follow strip.
        /// The tick lane, with `--lone`.
        fn tick_lane(&self) -> Option<NodeId> {
            let lanes = self.nodes::<LaneBody>();
            let tick = |id: &NodeId| {
                let kind = self.phases.body::<LaneBody>(*id).and_then(LaneBody::kind);
                matches!(kind, Some(LaneKind::Tick(_)))
            };
            let mut ticks = lanes.into_iter().filter(tick);
            let first = ticks.next();
            assert!(ticks.next().is_none(), "one tick lane at most");
            first
        }

        /// Send a lone tick numbered `seq`, its word `word`.
        fn send_tick(&self, seq: u64, word: u64) {
            let ticks = self.ticks.as_ref().expect("--lone");
            assert!(ticks.try_push(LoneTick { seq, word }).is_ok(), "taken");
        }

        fn lanes(&self) -> Vec<NodeId> {
            let lanes = self.nodes::<LaneBody>();
            assert_eq!(lanes.len(), 10);
            lanes
        }
    }

    /// `--ambients` turns `Run ambients` on at open; nothing else is
    /// taken, but an old LaunchServices `-psn_` argument is skipped.
    #[test]
    fn the_command_line_takes_ambients_and_the_tour_and_refuses_the_rest() {
        let off = Args {
            ambients: false,
            tour: false,
            lone: None,
        };
        assert_eq!(parse_args([]), Ok(off));
        assert_eq!(
            parse_args(["--ambients"]),
            Ok(Args {
                ambients: true,
                ..off
            })
        );
        assert_eq!(
            parse_args(["-psn_0_12345", "--ambients"]),
            Ok(Args {
                ambients: true,
                ..off
            })
        );
        assert_eq!(parse_args(["--tour"]), Ok(Args { tour: true, ..off }));
        assert_eq!(
            parse_args(["--ambients", "--tour"]),
            Ok(Args {
                ambients: true,
                tour: true,
                ..off
            })
        );
        // The lone ticks run their own tour on a still window.
        let lone = |leg| {
            Ok(Args {
                lone: Some(leg),
                ..off
            })
        };
        assert_eq!(parse_args(["--lone"]), lone(false));
        assert_eq!(parse_args(["--lone-leg"]), lone(true));
        assert_eq!(parse_args(["-psn_0_1", "--lone-leg"]), lone(true));
        for refused in [
            &["--lone", "--tour"][..],
            &["--ambients", "--lone"],
            &["--lone-leg", "--ambients"],
            &["--lone", "--lone-leg"],
            &["--lone", "--lone"],
            &["--lone-legs"],
        ] {
            assert!(parse_args(refused.iter().copied()).is_err(), "{refused:?}");
        }
        assert!(parse_args(["--ambient"]).is_err());
        assert!(parse_args(["--tours"]).is_err());
        assert!(parse_args(["--ambients", "x"]).is_err());
    }

    #[test]
    fn the_window_opens_idle_and_fits_1280_by_800() {
        for mut rig in [Rig::new(), Rig::lone()] {
            rig.frame();
            rig.fits();
        }
    }

    impl Rig {
        /// The window opened idle and every node lies in 1280 x 800.
        fn fits(&mut self) {
            let rig = self;
            assert!(rig.idle(), "nothing moves at open");
            assert_eq!(rig.phases.band_stats().live_emitters, 0);
            let mut stack = vec![rig.phases.root()];
            let mut seen = 0;
            while let Some(id) = stack.pop() {
                let r = rig.phases.abs_rect(id).expect("mounted");
                assert!(
                    r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 1_280.5 && r[1] + r[3] <= 800.5,
                    "node {id:?} at {r:?} lies outside 1280 x 800"
                );
                seen += 1;
                if let Some(children) = rig.phases.nodes().children(id) {
                    stack.extend(children);
                }
            }
            assert!(seen > 100, "{seen} nodes");
        }
    }

    /// `--lone`: a tick the inbox takes steps the tick lane's dot once, in
    /// one frame that runs Props on that lane alone, and the frame's build
    /// keeps the tick's word for the hooks. A tick numbered a whole round
    /// of steps later brings the dot home. Without `--lone` there is no
    /// tick lane.
    #[test]
    fn a_lone_tick_steps_the_tick_lane_once_and_its_frame_keeps_the_word() {
        assert_eq!(Rig::new().tick_lane(), None);
        let mut rig = Rig::lone();
        rig.frame();
        assert!(rig.idle(), "still at open");
        let lane = rig.tick_lane().expect("the tick lane");
        let value = |rig: &Rig| rig.phases.body::<LaneBody>(lane).expect("a lane").value();
        assert_eq!(value(&rig), 0.0);
        let word = lone::Tick {
            seq: 1,
            leg: 0,
            at: Duration::from_secs(3),
        }
        .pack();
        rig.send_tick(1, word);
        let before = rig.phases.visits();
        rig.frame();
        let ran = rig.phases.visits().since(before);
        assert_eq!(
            (ran.lane(BUILD), ran.lane(PROPS)),
            (0, 1),
            "the tick lane's Props"
        );
        assert_eq!(value(&rig), 1.0 / (super::gallery::TICK_STEPS - 1) as f32);
        assert_eq!(rig.applied.swap(0, Ordering::Relaxed), word);
        assert!(rig.idle(), "one frame a tick");
        rig.send_tick(super::gallery::TICK_STEPS, word);
        rig.frame();
        assert_eq!(value(&rig), 0.0);
    }

    /// `--lone`: ticks sent before a frame fold into the newest, which that
    /// one frame applies.
    #[test]
    fn ticks_sent_before_a_frame_fold_into_the_newest() {
        let mut rig = Rig::lone();
        rig.frame();
        let lane = rig.tick_lane().expect("the tick lane");
        let value = |rig: &Rig| rig.phases.body::<LaneBody>(lane).expect("a lane").value();
        let word = |seq: u32| {
            lone::Tick {
                seq,
                leg: 0,
                at: Duration::from_millis(2 * u64::from(seq)),
            }
            .pack()
        };
        for seq in 1..=3 {
            rig.send_tick(u64::from(seq), word(seq));
        }
        rig.frame();
        assert_eq!(value(&rig), 3.0 / (super::gallery::TICK_STEPS - 1) as f32);
        assert_eq!(rig.applied.swap(0, Ordering::Relaxed), word(3));
        assert!(rig.idle(), "one frame for the three");
    }

    #[test]
    fn play_starts_a_track_on_every_curve_lane_and_ends_each_after_900_ms() {
        let mut rig = Rig::new();
        let lanes = rig.lanes();
        let curves = &lanes[..6];
        let play = rig.only::<ButtonBody<SendLanes<6>, ()>>();
        rig.click(play);
        // The frame about to run stamps every track a lead before it.
        let start = rig.now() - LEAD;
        rig.frame();
        for &lane in curves {
            assert!(rig.value(lane) > 0.0, "every curve lane started");
        }
        assert!(rig.phases.next_anim_deadline(rig.now()).is_some());
        // 450 ms in: Snap is at its end, Linear about half way. A step
        // builds and lays out nothing; once Play's own press ease has
        // ended (with its one Paint back onto its origin row,
        // `chassis.rs` `write_props`), a step runs the six lanes' Props
        // and nothing else.
        while rig.at(rig.tick - 1) - start < Duration::from_micros(449_990) {
            let before = rig.phases.visits();
            rig.frame();
            let ran = rig.phases.visits().since(before);
            for lane in [BUILD, MEASURE, PLACE] {
                assert_eq!(ran.lane(lane), 0, "lane {lane} ran");
            }
            if rig.at(rig.tick - 1) - start > Duration::from_millis(250) {
                assert_eq!(ran.lane(PAINT), 0, "a step paints nothing");
                assert!(ran.lane(PROPS) <= 6, "the lanes' Props alone");
            }
        }
        let at = (rig.at(rig.tick - 1) - start).as_secs_f32() / 0.9;
        assert!((rig.value(curves[0]) - at).abs() < 1e-3, "Linear at {at}");
        assert!((rig.value(curves[0]) - 0.5).abs() < 0.01);
        assert_eq!(rig.value(curves[5]), 1.0, "Snap");
        assert!(rig.value(curves[1]) > rig.value(curves[0]), "EaseOut leads");
        // Past 900 ms every dot is at its end, and the window rests.
        while rig.at(rig.tick - 1) - start < super::gallery::TRAVEL {
            rig.frame();
        }
        for &lane in curves {
            assert_eq!(rig.value(lane), 1.0, "at the end");
        }
        rig.frame();
        assert!(rig.idle());
    }

    /// Finding: a Snap track is at its end from its first frame, but it is
    /// settled only after its duration (`Track::is_settled`,
    /// `kui-core/src/anim.rs`), so the Snap lane's Props runs every frame
    /// for 900 ms writing nothing new.
    #[test]
    #[ignore = "finding: a Snap track keeps its node's Props running for its whole duration"]
    fn a_snap_lane_rests_once_it_is_at_its_end() {
        let mut rig = Rig::new();
        let play = rig.only::<ButtonBody<SendLanes<6>, ()>>();
        rig.click(play);
        rig.frames(40);
        let before = rig.phases.visits();
        rig.frame();
        let ran = rig.phases.visits().since(before);
        assert_eq!(ran.lane(PROPS), 5, "the five lanes still moving, not Snap");
    }

    #[test]
    fn play_again_mid_flight_sends_the_curves_back_from_where_they_are() {
        let mut rig = Rig::new();
        let lanes = rig.lanes();
        let play = rig.only::<ButtonBody<SendLanes<6>, ()>>();
        rig.click(play);
        rig.frames(30);
        let linear = rig.value(lanes[0]);
        assert!(linear > 0.2 && linear < 0.5, "{linear}");
        rig.click(play);
        rig.frame();
        let back = rig.value(lanes[0]);
        assert!(
            back < linear && linear - back < 0.02,
            "{linear} then {back}"
        );
        rig.frame();
        assert!(rig.value(lanes[0]) < back, "heading back");
    }

    #[test]
    fn toggle_ends_mid_flight_keeps_each_springs_velocity() {
        let mut rig = Rig::new();
        let lanes = rig.lanes();
        let springs = &lanes[6..9];
        let toggle = rig.only::<ButtonBody<SendLanes<3>, ()>>();
        rig.click(toggle);
        let first = rig.now() - LEAD;
        rig.frames(12);
        rig.click(toggle);
        let turn = rig.now() - LEAD;
        let sample = rig.now();
        rig.frame();
        for &lane in springs {
            let Some(LaneKind::Spring(config)) = rig.lane(lane).kind() else {
                panic!("a spring lane");
            };
            let (pos, vel) = Spring::new(0.0, 0.0, SPAN, first, config).sample(turn, SCALE);
            assert!(vel > 100.0, "mid-flight toward the far end: {vel}");
            let kept = Spring::new(pos, vel, 0.0, turn, config).sample(sample, SCALE);
            let dropped = Spring::new(pos, 0.0, 0.0, turn, config).sample(sample, SCALE);
            assert!(
                (kept.0 - dropped.0).abs() > 1.0,
                "a kept velocity and a dropped one differ"
            );
            let body = rig.lane(lane);
            assert!(
                (body.value() - kept.0).abs() < 0.05,
                "position {} for {:?}",
                body.value(),
                kept
            );
            assert!(
                (body.velocity() - kept.1).abs() < 0.5,
                "velocity {} for {:?}",
                body.velocity(),
                kept
            );
        }
    }

    #[test]
    fn off_snaps_a_curve_lane_in_flight_to_its_end_on_the_next_frame() {
        let mut rig = Rig::new();
        let lanes = rig.lanes();
        let play = rig.only::<ButtonBody<SendLanes<6>, ()>>();
        rig.click(play);
        rig.frames(10);
        let linear = rig.value(lanes[0]);
        assert!(linear > 0.0 && linear < 0.2, "{linear}");
        rig.set_motion(MotionMode::Off);
        rig.frame();
        for &lane in &lanes[..6] {
            assert_eq!(rig.value(lane), 1.0, "snapped to its end");
        }
        assert_eq!(rig.phases.motion_mode(), MotionMode::Off);
        rig.frame();
        assert!(rig.idle());
    }

    #[test]
    fn calm_keeps_an_ease_playing_and_rests_the_drift() {
        let mut rig = Rig::new();
        rig.set_ambients(true);
        rig.frame();
        assert_eq!(rig.phases.band_stats().live_emitters, 1, "the drift plays");
        assert!(rig.phases.next_anim_deadline(rig.now()).is_some());
        rig.set_motion(MotionMode::Calm);
        let lanes = rig.lanes();
        let play = rig.only::<ButtonBody<SendLanes<6>, ()>>();
        rig.click(play);
        rig.frames(20);
        let a = rig.value(lanes[0]);
        rig.frame();
        let b = rig.value(lanes[0]);
        assert!(0.0 < a && a < b && b < 1.0, "the ease plays: {a} then {b}");
        rig.frames(110);
        assert_eq!(rig.value(lanes[0]), 1.0);
        assert_eq!(
            rig.phases.band_stats().live_emitters,
            1,
            "the drift is still registered"
        );
        assert!(rig.idle(), "and rests: no frame is due");
    }

    #[test]
    fn fire_plays_app0_on_the_watcher_alone() {
        let mut rig = Rig::new();
        let fire = rig.only::<ButtonBody<Action<GalleryState, ()>, ()>>();
        let watcher = rig.only::<ButtonBody<(), CueWatch<GalleryState, u32>>>();
        let (fire_row, watcher_row) = (rig.row_of(fire), rig.row_of(watcher));
        assert!(watcher_row.is_some() && fire_row != watcher_row);
        for shot in 1..=2_u32 {
            rig.click(fire);
            rig.frame();
            let fired = {
                let lease = rig.phases.lease();
                *lease
                    .state(rig.catalog.state)
                    .expect("state")
                    .fired
                    .get(&lease)
            };
            assert_eq!(fired, shot);
            let band = rig.band();
            let bursts: Vec<_> = band
                .iter()
                .filter(|r| r.count() == 40 && r.life_ms() == APP_BURST.life_ms)
                .collect();
            assert_eq!(bursts.len(), 1, "one App0 burst: {band:?}");
            assert_eq!(Some(bursts[0].row), watcher_row, "on the watcher");
            assert!(
                band.iter()
                    .all(|r| Some(r.row) == watcher_row || Some(r.row) == fire_row),
                "nothing else played"
            );
            rig.frames(120);
        }
    }

    #[test]
    fn run_ambients_mounts_a_drift_and_off_empties_the_band_and_idles() {
        let mut rig = Rig::new();
        rig.set_ambients(true);
        rig.frame();
        let stats = rig.phases.band_stats();
        assert_eq!(
            stats.live_emitters, 1,
            "the drift's band item, and no pulse"
        );
        let loops: Vec<_> = rig
            .band()
            .into_iter()
            .filter(EmitterRec::is_looping)
            .collect();
        assert_eq!(loops.len(), 1);
        // The readout's `gaps` read a gap past one refresh as a late step:
        // the drift must change perceptibly within a 240 Hz refresh.
        for scale in [1.0, SCALE] {
            assert!(
                loops[0].loop_step_ns(scale) < 4_166_666,
                "the drift steps every refresh"
            );
        }
        assert!(rig.phases.next_anim_deadline(rig.now()).is_some());
        rig.frames(30);
        // The readout tells a drift step by its build visiting no node.
        let now = rig.now();
        assert!(
            rig.phases
                .next_anim_deadline(now)
                .is_some_and(|due| due <= now),
            "the drift asks for this frame"
        );
        let before = rig.phases.visits();
        rig.frame();
        assert_eq!(rig.phases.band_stats().live_emitters, 1, "a drift step");
        assert_eq!(
            rig.phases.visits().since(before).nodes_visited(),
            0,
            "a drift step visits no node"
        );
        rig.set_ambients(false);
        rig.frame();
        assert_eq!(
            rig.phases.band_stats().live_emitters,
            0,
            "the band is empty"
        );
        rig.frame();
        assert!(rig.idle(), "the window goes idle");
    }

    /// `--ambients` mounts the drift on the window's first frame, as the
    /// toggle does on the frame after its click, and its steps visit no
    /// node (F-671).
    #[test]
    fn opened_with_ambients_the_first_frame_mounts_the_drift() {
        assert_eq!(
            Rig::new().phases.band_stats().live_emitters,
            0,
            "off by default"
        );
        let mut rig = Rig::opened(true);
        assert_eq!(rig.phases.band_stats().live_emitters, 1, "the drift");
        let loops = rig
            .band()
            .into_iter()
            .filter(EmitterRec::is_looping)
            .count();
        assert_eq!(loops, 1, "the drift loops from the first frame");
        rig.frames(30);
        let now = rig.now();
        assert!(
            rig.phases
                .next_anim_deadline(now)
                .is_some_and(|due| due <= now),
            "the drift asks for this frame"
        );
        let before = rig.phases.visits();
        rig.frame();
        assert_eq!(rig.phases.band_stats().live_emitters, 1, "a drift step");
        assert_eq!(
            rig.phases.visits().since(before).nodes_visited(),
            0,
            "a drift step visits no node"
        );
    }

    /// The records the last frame published on `node`'s row that `pick`
    /// takes.
    fn played(rig: &Rig, node: NodeId, pick: impl Fn(&EmitterRec) -> bool) -> usize {
        let row = rig.row_of(node);
        rig.band()
            .iter()
            .filter(|r| Some(r.row) == row && pick(r))
            .count()
    }

    fn is_burst(count: u16, life_ms: u16) -> impl Fn(&EmitterRec) -> bool {
        move |r| {
            r.kind() == Some(EmitterKind::Burst) && r.count() == count && r.life_ms() == life_ms
        }
    }

    fn is_ring(life_ms: u16) -> impl Fn(&EmitterRec) -> bool {
        move |r| r.kind() == Some(EmitterKind::Ring) && r.life_ms() == life_ms
    }

    /// Press Tab (down and up) before the next frame.
    fn tab(rig: &mut Rig) {
        let stamp = Stamp::at(rig.now());
        let mut pending = Pending::default();
        for pressed in [true, false] {
            let text = pending.text("");
            pending.push(Input::Key {
                key: Key::Named(NamedKey::Tab),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text,
                command: None,
                stamp,
            });
        }
        let now = rig.now();
        rig.phases.dispatch(&mut pending, now);
    }

    #[test]
    fn each_keys_own_effect_plays_on_its_cue() {
        let mut rig = Rig::new();
        let base = kui_widgets::feel::FINISHES + 1;
        // The Controls panel's finishes and Disabled, then Burst,
        // Ring, Sparks and Focus.
        let keys = rig.nodes::<ButtonBody<(), ()>>();
        assert_eq!(keys.len(), base + 4);
        let [burst_key, ring_key, sparks_key, focus_key] =
            [keys[base], keys[base + 1], keys[base + 2], keys[base + 3]];
        rig.click(burst_key);
        rig.frame();
        assert_eq!(
            played(&rig, burst_key, is_burst(24, 700)),
            1,
            "Activate: a burst"
        );
        rig.click(ring_key);
        rig.frame();
        assert_eq!(played(&rig, ring_key, is_ring(500)), 1, "PressIn: a ring");
        rig.click(sparks_key);
        rig.frame();
        assert_eq!(
            played(&rig, sparks_key, is_burst(16, 500)),
            1,
            "Blocked: sparks"
        );
        let mut tabs = 0;
        while rig.phases.focused() != Some(focus_key) {
            assert!(tabs < 64, "Tab reaches the Focus key");
            tab(&mut rig);
            rig.frame();
            tabs += 1;
        }
        assert_eq!(played(&rig, focus_key, is_ring(450)), 1, "FocusIn: a ring");
    }

    #[test]
    fn a_still_feel_skips_cue_effects_and_rests_ambients_but_the_lanes_and_the_fade_move() {
        let mut rig = Rig::new();
        let themes = rig.catalog.themes;
        assert!(themes.set_feel(&mut rig.phases.lease(), rig.catalog.still));
        rig.frames(2);
        let base = kui_widgets::feel::FINISHES + 1;
        let keys = rig.nodes::<ButtonBody<(), ()>>();
        rig.click(keys[base]);
        rig.frame();
        assert_eq!(
            played(&rig, keys[base], |_| true),
            0,
            "no burst under Still"
        );
        assert_eq!(rig.phases.band_stats().live_emitters, 0);
        rig.set_ambients(true);
        rig.frames(2);
        assert_eq!(rig.phases.band_stats().live_emitters, 0, "the drift rests");
        assert!(rig.idle(), "nothing waits for a frame");
        let play = rig.only::<ButtonBody<SendLanes<6>, ()>>();
        rig.click(play);
        rig.frames(10);
        let linear = rig.lanes()[0];
        assert!(rig.value(linear) > 0.0, "the lanes move");
        let _ = themes.set_palette(&mut rig.phases.lease(), rig.catalog.palettes[1]);
        rig.frame();
        assert!(rig.phases.palette_fading(), "the palette cross-fades");
    }

    #[test]
    fn the_feel_keys_check_the_feel_the_window_holds() {
        let mut rig = Rig::new();
        let keys = rig.nodes::<ToggleBody<SetFeel>>();
        assert_eq!(keys.len(), 2, "Still feel and Rubber");
        let (still, rubber) = (rig.catalog.still, rig.catalog.rubber);
        // The window's feel, and the pick the keys are checked by.
        let held = |rig: &mut Rig| {
            let lease = rig.phases.lease();
            let pick = *lease
                .state(rig.catalog.state)
                .expect("state")
                .feel
                .get(&lease);
            (rig.catalog.themes.feel(&lease), pick)
        };
        assert_eq!(held(&mut rig), (rubber, rubber), "it opens on Rubber");
        for (key, feel) in [(keys[0], still), (keys[1], rubber), (keys[1], rubber)] {
            rig.click(key);
            rig.frame();
            assert_eq!(held(&mut rig), (feel, feel));
        }
    }

    #[test]
    fn the_follow_dot_springs_after_the_pointer() {
        let mut rig = Rig::new();
        let strip = rig.lanes()[9];
        let r = rig.phases.abs_rect(strip).expect("mounted");
        let to = |share: f32| Point::new(r[0] + share * r[2], r[1] + 0.5 * r[3]);
        for share in [0.75, 0.25] {
            let mut pending = Pending::default();
            pending.push(Input::Move {
                at: to(share),
                stamp: Stamp::at(rig.now()),
            });
            let now = rig.now();
            rig.phases.dispatch(&mut pending, now);
            rig.frames(90);
            let want = share * r[2] - 6.0;
            assert!(
                (rig.value(strip) - want).abs() < 0.5,
                "at {} for {want}",
                rig.value(strip)
            );
        }
    }

    // -----------------------------------------------------------------------
    // The readout
    // -----------------------------------------------------------------------

    /// A timed record of frame `id`, presented at `presented_ns`.
    fn record(id: u64, presented_ns: u64) -> FrameTimings {
        let mut rec = FrameTimings::new(id);
        rec.native_period_ns = TICK_NS;
        rec.link_target = presented_ns;
        rec.presented_ns = presented_ns;
        rec.presented_source = PresentedSource::DrawablePresentedTime;
        rec.outcome = FrameOutcome::Submitted;
        rec.kind = Some(FrameKind::Animation);
        rec.stamps_ns[FrameStage::ProduceStart.index()] = presented_ns - 3_000_000;
        rec.stamps_ns[FrameStage::PresentCalled.index()] = presented_ns - 1_000_000;
        rec
    }

    const STEP: Option<Seen> = Some(Seen {
        target_ns: 0,
        sample_ns: 0,
        visited: 0,
        moved: false,
        events: Events::NONE,
        lowest: Lowest::NONE,
        context: None,
        tick: None,
    });

    /// A build that planned refresh `target_ns` and visited `visited` nodes.
    const fn built(target_ns: u64, visited: u64) -> Seen {
        Seen {
            target_ns,
            sample_ns: 0,
            visited,
            moved: false,
            events: Events::NONE,
            lowest: Lowest::NONE,
            context: None,
            tick: None,
        }
    }

    #[test]
    fn a_frame_is_late_against_the_refresh_its_build_planned() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let t = 10 * TICK_NS;
        // On time, and just under half a period late (TICK_NS is odd): on
        // time (the floor is 0).
        tally.fold(&record(1, t), Some(built(t, 5)), &mut carry);
        tally.fold(&record(2, t + TICK_NS / 2), Some(built(t, 5)), &mut carry);
        // A refresh past the planned one: late, though the ring's own
        // (replanned) target is met.
        tally.fold(&record(3, t + TICK_NS), Some(built(t, 5)), &mut carry);
        // No drawable time: neither timed nor late.
        let mut untimed = record(4, t + 3 * TICK_NS);
        untimed.presented_source = PresentedSource::PresentCallLowerBound;
        tally.fold(&untimed, Some(built(t, 5)), &mut carry);
        assert_eq!((tally.timed, tally.late), (3, 1));
        assert_eq!(tally.no_visit, 0, "nodes were visited");
        assert_eq!(tally.max_produce_ns, 2_000_000);
        assert_eq!(tally.period_ns, TICK_NS);
        // A no-visit frame a refresh past its build's plan: late among
        // them too.
        let t5 = t + 5 * TICK_NS;
        tally.fold(&record(5, t5), Some(built(t5 - TICK_NS, 0)), &mut carry);
        assert_eq!((tally.no_visit, tally.no_visit_late), (1, 1));
        assert_eq!((tally.timed, tally.late), (4, 2));
        // Exactly half a period rounds up (`refreshes_after_target` rounds
        // halves away from zero): late against floor 0, and a nanosecond
        // less is on time. An even period, so its half is exact.
        let (mut tally, mut carry) = (Tally::default(), Carry::default());
        let even = TICK_NS + 1;
        for (id, glass) in [(6, t), (7, t + even / 2 - 1), (8, t + even / 2)] {
            let mut rec = record(id, glass);
            rec.native_period_ns = even;
            tally.fold(&rec, Some(built(t, 5)), &mut carry);
        }
        assert_eq!(tally.floor, Some(0), "unpaced records: floor 0");
        assert_eq!((tally.timed, tally.late), (3, 1), "late at exactly half");
    }

    /// Record `rec` as the pacer read it: `late` refreshes after its
    /// (moved) target, its floor `floor` after the reading.
    fn paced(mut rec: FrameTimings, late: i8, floor: i8) -> FrameTimings {
        rec.pace = PaceSample::Read { late, floor };
        rec
    }

    /// F-449 / F-451: a paced frame reaches the glass floor·T after its
    /// target, so against half a period every frame read late. It is judged
    /// against the pacer's floor after its reading, its record's.
    #[test]
    fn a_frame_is_late_only_past_its_records_floor() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        // Refresh `k`, and a frame `id` built for refresh `target`, as the
        // pacer read it at floor `floor`.
        let at = |k: u64| (10 + k) * TICK_NS;
        let frame =
            |tally: &mut Tally, carry: &mut Carry, id: u64, target: u64, glass: u64, floor| {
                let depth = i8::try_from(glass - target).expect("a few refreshes");
                let rec = paced(record(id, at(glass)), depth, floor);
                tally.fold(&rec, Some(built(at(target), 5)), carry);
            };
        // Floor 2: four frames on time, two refreshes after their targets.
        for k in 1..=4 {
            frame(&mut tally, &mut carry, k, k, k + 2, 2);
        }
        assert_eq!((tally.timed, tally.late), (4, 0), "at the floor: on time");
        assert_eq!(tally.floor, Some(2));
        // One a refresh past it: late.
        frame(&mut tally, &mut carry, 5, 5, 8, 2);
        assert_eq!(tally.late, 1, "one late");
        // A replanned frame: the pacer moved it to the next refresh, which it
        // made (the ring's target, late 2 after it), so it is late against
        // the one its build planned.
        let mut moved = paced(record(6, at(9)), 2, 2);
        moved.link_target = at(7);
        tally.fold(&moved, Some(built(at(6), 5)), &mut carry);
        assert_eq!(tally.late, 2, "replanned: late");
        frame(&mut tally, &mut carry, 7, 8, 10, 2);
        assert_eq!((tally.timed, tally.late, tally.floor_changes), (7, 2, 0));
        // A path a refresh deeper: late until the pacer's floor follows it,
        // then on time; one change.
        frame(&mut tally, &mut carry, 8, 9, 12, 2);
        frame(&mut tally, &mut carry, 9, 10, 13, 3);
        frame(&mut tally, &mut carry, 10, 11, 14, 3);
        assert_eq!(
            (tally.late, tally.floor, tally.floor_changes),
            (3, Some(3), 1)
        );
        // A run deep from its start reads on time: the pacer's floor is
        // that depth.
        let (mut tally, mut carry) = (Tally::default(), Carry::default());
        for k in 1..=4 {
            frame(&mut tally, &mut carry, k, k, k + 3, 3);
        }
        assert_eq!((tally.timed, tally.late), (4, 0));
    }

    /// F-449: a paced frame's glass error is how far from its glass
    /// estimate it reached the glass, to the nearest refresh; an unpaced
    /// frame has no estimate and is not counted.
    #[test]
    fn a_frame_off_its_glass_estimate_reads_as_a_glass_error() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let even = TICK_NS + 1;
        let t = 10 * even;
        for (id, presented, glass) in [
            (1, t, t),
            (2, t + even / 2 - 1, t),
            (3, t + even / 2, t),
            (4, t + 2 * even, t + even),
            (5, t, 0),
        ] {
            let mut rec = paced(record(id, presented), 2, 2);
            rec.native_period_ns = even;
            rec.glass_ns = glass;
            tally.fold(&rec, Some(built(t, 5)), &mut carry);
        }
        assert_eq!((tally.glass_timed, tally.glass_off), (4, 2));
        let mut untimed = paced(record(6, t + 4 * even), 2, 2);
        untimed.glass_ns = t;
        untimed.presented_source = PresentedSource::PresentCallLowerBound;
        tally.fold(&untimed, Some(built(t, 5)), &mut carry);
        assert_eq!((tally.glass_timed, tally.glass_off), (4, 2), "untimed");
    }

    /// A frame the pacer moved (rule 7) carries its moved estimate, which
    /// it reaches the glass at; it sampled at the unmoved one, which the
    /// hooks kept, and reads off by the move. An unpaced frame (no
    /// estimate) is not judged, whatever it sampled at.
    #[test]
    fn a_moved_frame_reads_off_by_what_it_sampled() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let even = TICK_NS + 1;
        let t = 10 * even;
        let sampled = |target_ns, sample_ns| Seen {
            target_ns,
            sample_ns,
            visited: 5,
            moved: false,
            events: Events::NONE,
            lowest: Lowest::NONE,
            context: None,
            tick: None,
        };
        let mut moved = paced(record(1, t + even), 1, 1);
        moved.native_period_ns = even;
        moved.glass_ns = t + even;
        tally.fold(&moved, Some(sampled(t - even, t)), &mut carry);
        assert_eq!((tally.glass_timed, tally.glass_off), (1, 1), "moved");
        let mut kept = paced(record(2, t + 2 * even), 1, 1);
        kept.native_period_ns = even;
        kept.glass_ns = t + 2 * even;
        tally.fold(&kept, Some(sampled(t + even, t + 2 * even)), &mut carry);
        assert_eq!((tally.glass_timed, tally.glass_off), (2, 1), "on its glass");
        let mut unpaced = record(3, t + 3 * even);
        unpaced.native_period_ns = even;
        tally.fold(&unpaced, Some(sampled(t + 3 * even, t)), &mut carry);
        assert_eq!((tally.glass_timed, tally.glass_off), (2, 1), "unpaced");
    }

    /// F-451: a timed frame the pacer did not read (a window's first frames,
    /// those after a display change) is not judged; an unpaced one is
    /// judged against floor 0.
    #[test]
    fn an_unread_frame_is_not_judged_and_an_unpaced_one_is_judged_against_floor_0() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let at = |k: u64| (10 + k) * TICK_NS;
        let mut unread = record(1, at(3));
        unread.pace = PaceSample::Unread;
        tally.fold(&unread, Some(built(at(1), 5)), &mut carry);
        assert_eq!((tally.timed, tally.late, tally.unread), (0, 0, 1));
        assert_eq!(tally.floor, None, "no floor from it");
        tally.fold(
            &paced(record(2, at(4)), 2, 2),
            Some(built(at(2), 5)),
            &mut carry,
        );
        assert_eq!((tally.timed, tally.late, tally.floor), (1, 0, Some(2)));
        // Unpaced (the slots): floor 0, so a refresh after its target is
        // late.
        let unpaced = record(3, at(4));
        assert_eq!(unpaced.pace, PaceSample::Unpaced);
        tally.fold(&unpaced, Some(built(at(3), 5)), &mut carry);
        assert_eq!((tally.timed, tally.late, tally.floor), (2, 1, Some(0)));
        // An untimed unread frame is neither.
        let mut untimed = record(4, at(6));
        untimed.pace = PaceSample::Unread;
        untimed.presented_source = PresentedSource::PresentCallLowerBound;
        tally.fold(&untimed, Some(built(at(4), 5)), &mut carry);
        assert_eq!((tally.timed, tally.unread), (2, 1));
    }

    #[test]
    fn a_scan_folds_each_record_once_and_copies_only_what_it_has_not_folded() {
        let ring = FrameTimingsRing::new(super::RING);
        let mut folder = Folder::new(Arc::new(Probe::new()));
        let at = |id: u64| 10 * TICK_NS + id * TICK_NS;
        for id in 1..=3 {
            ring.commit(record(id, at(id)));
        }
        let mut tally = Tally::default();
        assert_eq!(folder.scan(&ring, &mut tally, false), 3);
        assert_eq!(tally.timed, 3);
        assert_eq!(folder.scan(&ring, &mut tally, false), 0, "none twice");
        // Frame 4 still waits for its drawable's time, and holds 5 back.
        let mut waiting = record(4, at(4));
        waiting.presented_source = PresentedSource::PresentCallLowerBound;
        ring.commit(waiting);
        ring.commit(record(5, at(5)));
        assert_eq!(folder.scan(&ring, &mut tally, false), 0, "held back");
        // HOLD frames later it folds without its time, and the rest after.
        for id in 6..=4 + HOLD {
            ring.commit(record(id, at(id)));
        }
        let mut tally = Tally::default();
        assert_eq!(folder.scan(&ring, &mut tally, false), HOLD as usize + 1);
        assert_eq!(tally.timed, HOLD);
        // When the window goes idle, `all` folds a record still waiting.
        let mut waiting = record(5 + HOLD, at(5 + HOLD));
        waiting.presented_source = PresentedSource::PresentCallLowerBound;
        ring.commit(waiting);
        assert_eq!(folder.scan(&ring, &mut Tally::default(), false), 0);
        assert_eq!(folder.scan(&ring, &mut Tally::default(), true), 1);
        // A busy ring: a scan copies the new records and the margin, not
        // the whole ring.
        for id in 6 + HOLD..400 {
            ring.commit(record(id, at(id)));
        }
        assert_eq!(
            folder.scan(&ring, &mut Tally::default(), false),
            394 - HOLD as usize
        );
        for id in 400..402 {
            ring.commit(record(id, at(id)));
        }
        assert_eq!(folder.scan(&ring, &mut Tally::default(), false), 2);
        assert_eq!(folder.records.len(), 2 + HOLD as usize);
    }

    /// A no-visit record of frame `id` a refresh after frame `id - 1`, with
    /// its build in `probe`.
    fn no_visit_step(ring: &FrameTimingsRing, probe: &Probe, id: u64) {
        let slot = probe.slot(id);
        slot.target_ns.store(0, Ordering::Relaxed);
        slot.visited.store(0, Ordering::Relaxed);
        slot.frame_id.store(id, Ordering::Release);
        ring.commit(record(id, 10 * TICK_NS + id * TICK_NS));
    }

    #[test]
    fn a_scan_misses_no_record_when_many_land_between_its_two_reads() {
        let ring = FrameTimingsRing::new(super::RING);
        let probe = Arc::new(Probe::new());
        let mut folder = Folder::new(Arc::clone(&probe));
        for id in 1..=120 {
            no_visit_step(&ring, &probe, id);
        }
        let mut tally = Tally::default();
        assert_eq!(folder.scan(&ring, &mut tally, false), 120);
        // The scan reads the commits, then HOLD + 1 more land before it
        // copies: past the margin.
        let committed = ring.total_committed();
        for id in 121..=121 + HOLD {
            no_visit_step(&ring, &probe, id);
        }
        assert_eq!(
            folder.scan_from(&ring, committed, &mut tally, false),
            HOLD as usize + 1,
            "every record folds"
        );
        assert_eq!(tally.no_visit, 121 + HOLD);
        assert_eq!(tally.missed(), 0, "no gap from a skipped record");
        // Records the ring overwrote before a scan break the chain.
        for id in 122 + HOLD..122 + HOLD + super::RING as u64 + 10 {
            no_visit_step(&ring, &probe, id);
        }
        let mut tally = Tally::default();
        assert_eq!(folder.scan(&ring, &mut tally, false), super::RING);
        assert_eq!(tally.missed(), 0, "no gap across the hole");
    }

    #[test]
    fn no_visit_frames_count_their_gaps_and_any_other_frame_breaks_the_run() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let mut at = 100 * TICK_NS;
        let mut id = 1;
        let mut step =
            |tally: &mut Tally, carry: &mut Carry, refreshes: u64, seen: Option<Seen>| {
                at += refreshes * TICK_NS;
                let mut rec = record(id, at);
                if seen != STEP {
                    rec.kind = Some(FrameKind::Input);
                    rec.input_count = 1;
                }
                tally.fold(&rec, seen, carry);
                id += 1;
            };
        // Steps a refresh apart, one two apart (F-446), then a frame with
        // input: the gap across it is not counted.
        for gap in [0, 1, 1, 2, 1] {
            step(&mut tally, &mut carry, gap, STEP);
        }
        step(&mut tally, &mut carry, 1, Some(built(0, 9)));
        step(&mut tally, &mut carry, 2, STEP);
        assert_eq!(tally.no_visit, 6);
        let mut gaps = [0; GAPS];
        gaps[1] = 3;
        gaps[2] = 1;
        assert_eq!(tally.gaps, gaps);
        assert_eq!(tally.missed(), 1, "the gap past one refresh");
        // A frame whose build the hooks did not see is not one.
        assert!(!super::no_visit(&record(99, at), None));
    }

    #[test]
    fn the_lines_name_every_reading() {
        let mut gaps = [0; GAPS];
        gaps[1] = 118;
        gaps[2] = 1;
        let mut land = [0; LAND];
        land[2] = 119;
        let tally = Tally {
            timed: 119,
            floor: Some(2),
            floor_changes: 0,
            unread: 0,
            glass_timed: 119,
            period_ns: TICK_NS,
            max_produce_ns: 3_120_000,
            max_wait_ns: 210_000,
            no_visit: 120,
            gaps,
            land,
            ..Tally::default()
        };
        let counts = Counts {
            built: 121,
            shown: 121,
            replans: 0,
            probes: 1,
            rule4: [1, 0, 2, 0, 3],
        };
        let allocs = Allocs {
            untagged: 0,
            own: 0,
        };
        assert_eq!(
            line(Duration::from_secs(12), counts, &tally, allocs),
            "motion_gallery: 12.0 s | built 121 shown 121 | period 8.333 ms (120.0 Hz) \
             | late 0 of 119 floor 2 changes 0 unread 0 | glass err 0 of 119 slew 0 x 0 \
             | replans 0 kept 0 probes 1 latch 0 | max produce->present 3.12 ms wait 0.21 ms \
             | land 2:119 | no-visit 120 late 0 gaps 1:118 2:1 | allocs untagged 0 own 0"
        );
        assert!(
            summary(Duration::from_secs(40), counts, &tally, allocs).ends_with(
                "gaps 1:118 2:1 (over 1 refresh: 1) | allocs since start untagged 0 own 0 \
                 | rule 4 restores 1 confirms 0 shallow held 2 dropped 0 checks dropped 3"
            )
        );
        assert!(line(Duration::ZERO, counts, &Tally::default(), allocs).contains("period ? "));
        let after = Tally {
            timed: 2,
            floor_changes: 1,
            unread: 3,
            period_ns: TICK_NS,
            ..Tally::default()
        };
        assert_eq!(
            tail_line(
                Duration::from_secs(13),
                Counts::default(),
                &after,
                Allocs {
                    untagged: 3,
                    own: 0
                }
            ),
            "motion_gallery: 13.0 s | after the last frame | period 8.333 ms (120.0 Hz) \
             | late 0 of 2 floor ? changes 1 unread 3 | glass err 0 of 0 slew 0 x 0 \
             | replans 0 kept 0 probes 0 latch 0 | max produce->present 0.00 ms wait 0.00 ms \
             | land - | no-visit 0 late 0 gaps - | allocs untagged 3 own 0"
        );
    }

    /// Each line ends with the window's state and the tour's (F-690), as
    /// the module's readout example shows.
    #[test]
    fn a_line_ends_with_the_window_and_the_tour() {
        let watch = Watch::default();
        assert_eq!(
            with_window("motion_gallery: 1.0 s | built 1".to_owned(), &watch, 0),
            "motion_gallery: 1.0 s | built 1 | window ? changed 0 | space ? app ?"
        );
        watch.note(WindowState {
            screen: Some(Place {
                index: 0,
                hz: 120,
                adaptive: true,
            }),
            full_screen: false,
            part_off: false,
            visible: true,
            on_active_space: true,
            app_active: true,
        });
        watch.set_tour(TourStatus::Hold('A'));
        let mut gaps = [0; GAPS];
        gaps[1] = 118;
        gaps[2] = 1;
        let tally = Tally {
            timed: 119,
            floor: Some(2),
            glass_timed: 119,
            period_ns: TICK_NS,
            max_produce_ns: 3_120_000,
            no_visit: 120,
            gaps,
            ..Tally::default()
        };
        let counts = Counts {
            built: 121,
            shown: 121,
            ..Counts::default()
        };
        assert_eq!(
            with_window(
                line(Duration::from_secs(12), counts, &tally, Allocs::default()),
                &watch,
                0
            ),
            "motion_gallery: 12.0 s | built 121 shown 121 | period 8.333 ms (120.0 Hz) \
             | late 0 of 119 floor 2 changes 0 unread 0 | glass err 0 of 119 slew 0 x 0 \
             | replans 0 kept 0 probes 0 latch 0 | max produce->present 3.12 ms wait 0.00 ms \
             | land - | no-visit 120 late 0 gaps 1:118 2:1 | allocs untagged 0 own 0 \
             | window 120 Hz adaptive windowed visible changed 0 | tour A hold \
             | space active app active"
        );
    }

    /// The clock line gives the readout's 0 in Unix time.
    #[test]
    fn the_clock_line_gives_the_readouts_zero_in_unix_time() {
        let opened = Instant::now();
        let text = clock_line(opened);
        let unix: f64 = text
            .strip_prefix("motion_gallery: clock 0.0 s = unix ")
            .and_then(|rest| rest.strip_suffix(" s"))
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or_else(|| panic!("{text}"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970")
            .as_secs_f64();
        assert!(
            (now - unix - opened.elapsed().as_secs_f64()).abs() < 0.5,
            "{text}"
        );
        let earlier = Instant::now()
            .checked_sub(Duration::from_secs(30))
            .expect("the clock reaches back 30 s");
        let back: f64 = clock_line(earlier)["motion_gallery: clock 0.0 s = unix ".len()..]
            .trim_end_matches(" s")
            .parse()
            .expect("seconds");
        assert!((unix - back - 30.0).abs() < 0.5, "{back} against {unix}");
    }

    #[test]
    fn the_start_banner_names_the_untagged_allocations_known_source_in_one_short_line() {
        let note = super::UNTAGGED_NOTE;
        assert!(note.starts_with("allocs untagged: "));
        assert!(note.contains("wgpu") && note.contains("present path") && note.contains("F-448"));
        assert!(
            !note.contains('\n') && note.len() <= 100,
            "{} chars",
            note.len()
        );
    }

    #[test]
    fn a_slot_other_than_the_period_is_printed_beside_it() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let t = 10 * TICK_NS;
        // A half-rate slot.
        let mut rec = record(1, t);
        rec.link_timestamp = t - 2 * TICK_NS;
        tally.fold(&rec, None, &mut carry);
        assert_eq!(tally.slot_ns, 2 * TICK_NS);
        let mut out = String::new();
        super::body(&mut out, Counts::default(), &tally);
        assert!(
            out.starts_with(" | period 8.333 ms (120.0 Hz) slot 16.667 ms |"),
            "{out}"
        );
        // A second whose newest record has a full-rate slot clears it.
        let mut newer = Tally::default();
        let mut rec = record(2, t + TICK_NS);
        rec.link_timestamp = t;
        newer.fold(&rec, None, &mut carry);
        assert_eq!(newer.slot_ns, 0);
        tally.merge(&newer);
        assert_eq!(tally.slot_ns, 0, "the newest second's slot");
        // A record without a period says nothing about the slot.
        let mut rec = record(3, t + 2 * TICK_NS);
        rec.link_timestamp = t - TICK_NS;
        rec.native_period_ns = 0;
        tally.fold(&rec, None, &mut carry);
        assert_eq!(tally.slot_ns, 0);
    }

    #[test]
    fn the_hooks_allocate_nothing() {
        let probe = Arc::new(Probe::new());
        let mut hooks = hooks(&probe);
        let mut phases = Phases::new(Config::default(), || {}, ());
        let visits = phases.visits();
        let mut lease = phases.lease();
        let mut presented = hooks.presented.take().expect("a presented hook");
        let mut paced = hooks.paced.take().expect("a paced hook");
        let before = Snapshot::now();
        for frame_id in 1..=64 {
            let target_ns = 1_000 * frame_id;
            (hooks.before)(&mut lease, frame_id, target_ns, target_ns + 1, visits);
            (hooks.after)(frame_id, visits, true);
            presented(frame_id, false);
            let counts = PaceCounts {
                probes: frame_id,
                ..PaceCounts::default()
            };
            paced(frame_id, None, counts);
        }
        assert_eq!(Snapshot::now().since(before).allocs(), 0);
        // A positive control: one allocation on this thread counts, and
        // the probe reads it at its next hook.
        let seen = probe.allocs();
        let before = Snapshot::now();
        let boxed = std::hint::black_box(Box::new(7_u64));
        assert_eq!(Snapshot::now().since(before).allocs(), 1);
        (hooks.after)(65, visits, true);
        let counted = probe.allocs().since(seen);
        assert_eq!(counted.untagged + counted.own, 1, "the probe counts it");
        drop(boxed);
        assert_eq!(
            probe.seen(64),
            Some(Seen {
                target_ns: 64_000,
                sample_ns: 64_001,
                visited: 0,
                moved: false,
                events: Events {
                    probe: 1,
                    ..Events::NONE
                },
                lowest: Lowest::NONE,
                context: None,
                tick: None,
            })
        );
        assert_eq!(probe.seen(SLOTS_PLUS_64), None, "a slot holds one frame");
    }

    /// The presented hook keeps whether the pacer moved the frame, and the
    /// paced hook what the pacer's counts gained at its reading, on the
    /// frame's slot; the pacer's probes so far reach the line's counts. A
    /// slot that holds another frame is left alone, and a build clears what
    /// the slot's last frame had.
    #[test]
    fn the_hooks_keep_each_frames_move_and_the_pacers_events() {
        let probe = Arc::new(Probe::new());
        let mut hooks = hooks(&probe);
        let mut phases = Phases::new(Config::default(), || {}, ());
        let visits = phases.visits();
        let mut lease = phases.lease();
        let mut presented = hooks.presented.take().expect("a presented hook");
        let mut paced = hooks.paced.take().expect("a paced hook");
        for frame_id in 1..=3 {
            (hooks.before)(&mut lease, frame_id, 0, 0, visits);
            (hooks.after)(frame_id, visits, true);
        }
        presented(2, true);
        presented(3, false);
        let first = PaceCounts {
            skips: 1,
            skipped_targets: 2,
            probes: 1,
            replans: 3,
            acquire_kept: 1,
            dropped_after_idle: 1,
            ..PaceCounts::default()
        };
        paced(1, None, first);
        let second = PaceCounts {
            floor_rises: 1,
            rise_checks: 1,
            acquire_overruns: 300,
            ..first
        };
        paced(2, None, second);
        let seen = |id| probe.seen(id).expect("seen");
        assert_eq!(
            (seen(1).moved, seen(2).moved, seen(3).moved),
            (false, true, false)
        );
        assert_eq!(
            seen(1).events,
            Events {
                skip: 2,
                probe: 1,
                wake: 3,
                held: 1,
                drop: 1,
                ..Events::NONE
            }
        );
        assert_eq!(
            seen(2).events,
            Events {
                rise: 1,
                check: 1,
                overrun: 255,
                ..Events::NONE
            },
            "the gain since the reading before, held to 255"
        );
        assert_eq!(seen(3).events, Events::NONE, "not read yet");
        assert_eq!(probe.probes.load(Ordering::Relaxed), 1);
        // A reading of a frame whose slot holds another: its slot is left
        // alone, and the next reading's gain counts from it.
        paced(
            2 + super::SLOTS as u64,
            None,
            PaceCounts {
                probes: 2,
                ..second
            },
        );
        assert_eq!(seen(2).events.probe, 0);
        paced(
            3,
            None,
            PaceCounts {
                probes: 3,
                ..second
            },
        );
        assert_eq!(seen(3).events.probe, 1);
        // A build clears its slot's move and events.
        let again = 3 + super::SLOTS as u64;
        (hooks.after)(again, visits, true);
        assert_eq!(
            probe.seen(again).map(|s| (s.moved, s.events)),
            Some((false, Events::NONE))
        );
        for events in [
            Events::NONE,
            seen(1).events,
            Events {
                skip: 255,
                probe: 1,
                rise: 2,
                check: 3,
                wake: 4,
                held: 5,
                overrun: 6,
                drop: 255,
            },
        ] {
            assert_eq!(Events::unpack(events.pack()), events);
        }
    }

    /// F-807: the first build that presents keeps the lone tick applied,
    /// once (one that does not present leaves it); the pacer's reading
    /// keeps what it read the frame with and the rule-4 counts it moved,
    /// held to 255, and the totals so far. A frame with no reading keeps no
    /// context.
    #[test]
    fn the_hooks_keep_the_lone_tick_and_what_the_pacer_read_with() {
        let probe = Arc::new(Probe::new());
        let mut hooks = hooks(&probe);
        let mut phases = Phases::new(Config::default(), || {}, ());
        let visits = phases.visits();
        let mut lease = phases.lease();
        let mut paced = hooks.paced.take().expect("a paced hook");
        let tick = lone::Tick {
            seq: 7,
            leg: 4,
            at: Duration::from_millis(12_345),
        };
        probe.applied.store(tick.pack(), Ordering::Relaxed);
        for (frame_id, present) in [(1, true), (2, true), (3, false)] {
            (hooks.before)(&mut lease, frame_id, 0, 0, visits);
            (hooks.after)(frame_id, visits, present);
        }
        let seen = |id| probe.seen(id).expect("seen");
        assert_eq!(
            (seen(1).tick, seen(2).tick),
            (Some(tick), None),
            "taken once"
        );
        probe.applied.store(tick.pack(), Ordering::Relaxed);
        for (frame_id, present) in [(4, false), (5, true)] {
            (hooks.before)(&mut lease, frame_id, 0, 0, visits);
            (hooks.after)(frame_id, visits, present);
        }
        assert_eq!(
            (seen(4).tick, seen(5).tick),
            (None, Some(tick)),
            "left for the frame that shows it"
        );
        assert_eq!((seen(1).context, seen(1).lowest), (None, Lowest::default()));
        let context = ReadingContext {
            after_idle: true,
            lead: LeadCause::AfterIdle,
            lowest: Some(2),
            recheck: Some(RecheckState::Armed { last: true }),
            unconfirmed: Some((3, Some(RecheckState::Done))),
        };
        let counts = PaceCounts {
            lowest_restores: 1,
            shallow_held: 2,
            rise_checks_dropped: 1,
            ..PaceCounts::default()
        };
        let reading = PaceReading {
            context,
            ..PaceReading::default()
        };
        paced(1, Some(reading), counts);
        assert_eq!(seen(1).context, Some(Context(context)));
        let gained = Lowest {
            restore: 1,
            shallow_held: 2,
            check_dropped: 1,
            ..Lowest::default()
        };
        assert_eq!(seen(1).lowest, gained);
        let more = PaceCounts {
            lowest_confirms: 300,
            ..counts
        };
        paced(2, None, more);
        assert_eq!(seen(2).context, None, "no reading");
        let held = Lowest {
            confirm: 255,
            ..Lowest::default()
        };
        assert_eq!(seen(2).lowest, held);
        let totals: Vec<u64> = probe
            .rule4
            .iter()
            .map(|total| total.load(Ordering::Relaxed))
            .collect();
        assert_eq!(totals, [1, 300, 2, 0, 1], "the totals so far");
        // A build clears its slot's context and counts.
        let again = 1 + super::SLOTS as u64;
        (hooks.after)(again, visits, true);
        let cleared = probe.seen(again).expect("seen");
        assert_eq!(
            (cleared.context, cleared.lowest, cleared.tick),
            (None, Lowest::default(), None)
        );
    }

    /// F-807: what the pacer read a frame with, and the rule-4 counts, each
    /// in one word and back. A floor past an `i8` is held to its end.
    #[test]
    fn a_context_and_the_rule_4_counts_pack_into_one_word_each() {
        let states = [
            None,
            Some(RecheckState::Armed { last: false }),
            Some(RecheckState::Armed { last: true }),
            Some(RecheckState::Running { last: false }),
            Some(RecheckState::Running { last: true }),
            Some(RecheckState::Done),
        ];
        let leads = [
            LeadCause::Warm,
            LeadCause::AfterIdle,
            LeadCause::Unwarmed,
            LeadCause::Recheck,
            LeadCause::Check,
        ];
        for (at, lead) in leads.into_iter().enumerate() {
            for recheck in states {
                for stood_for in states {
                    for lowest in [None, Some(0), Some(3), Some(-1), Some(127)] {
                        for unconfirmed in [None, Some((1, stood_for)), Some((-2, stood_for))] {
                            let context = ReadingContext {
                                after_idle: at % 2 == 0,
                                lead,
                                lowest,
                                recheck,
                                unconfirmed,
                            };
                            let word = Context(context).pack();
                            assert_ne!(word, 0);
                            assert_eq!(Context::unpack(word), Some(Context(context)));
                        }
                    }
                }
            }
        }
        assert_eq!(Context::unpack(0), None);
        for (lowest, held) in [(1_000, 127), (-1_000, -128)] {
            let far = ReadingContext {
                lowest: Some(lowest),
                ..ReadingContext::default()
            };
            let read = Context::unpack(Context(far).pack()).map(|c| c.0.lowest);
            assert_eq!(read, Some(Some(held)), "{lowest}");
        }
        let all = Lowest {
            restore: 1,
            confirm: 2,
            shallow_held: 3,
            shallow_dropped: 4,
            check_dropped: 255,
        };
        for lowest in [Lowest::default(), all] {
            assert_eq!(Lowest::unpack(lowest.pack()), lowest);
        }
    }

    /// F-707: of the glass errors on frames not late, `slew` counts those
    /// whose estimate was off its floor times the period by a sixteenth of
    /// a period or more (still following a floor change), `x` the rest. A
    /// late frame's error is neither, nor an unread one's.
    #[test]
    fn a_glass_error_on_time_is_slew_or_x_by_the_estimates_offset() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let t = 100 * TICK_NS;
        // A frame planned for `t`, read at floor `floor`, its build sampling
        // at `t + offset`, presented at `t + presented`.
        let mut fold = |tally: &mut Tally, id, floor: i8, offset: u64, presented: u64| {
            let depth = i8::try_from((presented + TICK_NS / 2) / TICK_NS).expect("small");
            let mut rec = paced(record(id, t + presented), depth, floor);
            rec.link_target = t;
            rec.glass_ns = t + offset;
            let seen = Seen {
                target_ns: t,
                sample_ns: t + offset,
                ..built(t, 5)
            };
            tally.fold(&rec, Some(seen), &mut carry)
        };
        // At its floor, estimate on the floor: no error.
        let frame = fold(&mut tally, 1, 2, 2 * TICK_NS, 2 * TICK_NS);
        assert_eq!((frame.glass_err, frame.slew), (Some(0), None));
        // The floor fell to 1 while the estimate still sat at 2: on time
        // against floor 1, a refresh early against its estimate: slew.
        let frame = fold(&mut tally, 2, 1, 2 * TICK_NS, TICK_NS);
        assert_eq!((frame.glass_err, frame.slew), (Some(-1), Some(true)));
        // Halfway through the slew (an eighth of a refresh a frame), still
        // half a refresh off: slew.
        fold(&mut tally, 3, 1, TICK_NS + TICK_NS / 2 + 1, TICK_NS);
        // The estimate at its floor, the frame presented off the grid a
        // little over half a refresh after its target: read at depth 1, at
        // its floor, yet a refresh early to its estimate: x. (The pacer's
        // floor after a reading is never above it, so only such an edge
        // reaches x.)
        let frame = fold(
            &mut tally,
            4,
            1,
            TICK_NS + TICK_NS / 17,
            TICK_NS / 2 + TICK_NS / 32,
        );
        assert_eq!(
            (frame.glass_err, frame.slew, frame.late, frame.pace_late),
            (Some(-1), Some(false), false, Some(1))
        );
        // A late frame's error is lateness, neither.
        let frame = fold(&mut tally, 5, 1, TICK_NS, 2 * TICK_NS);
        assert!(frame.late);
        assert_eq!(
            (tally.glass_off, tally.glass_slew, tally.glass_x, tally.late),
            (4, 2, 1, 1)
        );
        // An unread frame's error is neither.
        let mut unread = record(6, t + TICK_NS);
        unread.link_target = t;
        unread.glass_ns = t + 2 * TICK_NS;
        unread.pace = PaceSample::Unread;
        tally.fold(&unread, None, &mut carry);
        assert_eq!(
            (tally.glass_off, tally.glass_slew, tally.glass_x),
            (5, 2, 1)
        );
        let mut merged = Tally::default();
        merged.merge(&tally);
        assert_eq!((merged.glass_slew, merged.glass_x), (2, 1));
    }

    /// F-691 b / F-707: a latch miss is a judged frame late, not moved, its
    /// produce->present under half a period; the landings count the
    /// pacer's own readings by depth; the wait is the longest acquire.
    #[test]
    fn latch_misses_landings_and_the_longest_acquire_are_counted() {
        let mut tally = Tally::default();
        let mut carry = Carry::default();
        let t = 100 * TICK_NS;
        let frame = |id, depth: u64, floor: i8, produce: u64, wait: u64, moved: bool| {
            let mut rec = paced(
                record(id, t + depth * TICK_NS),
                i8::try_from(depth).expect("small"),
                floor,
            );
            rec.link_target = t;
            rec.stamps_ns[FrameStage::ProduceStart.index()] = t - produce;
            rec.stamps_ns[FrameStage::PresentCalled.index()] = t;
            rec.stamps_ns[FrameStage::Published.index()] = t - produce + 100_000;
            rec.stamps_ns[FrameStage::Acquired.index()] = t - produce + 100_000 + wait;
            let seen = Seen {
                moved,
                ..built(t, 5)
            };
            (rec, seen)
        };
        let fast = TICK_NS / 2 - 1;
        let cases = [
            // Late, not moved, fast: a latch miss.
            frame(1, 2, 1, fast, 50_000, false),
            // Late and moved: the move, not the latch.
            frame(2, 2, 1, fast, 2_400_000, true),
            // Late after a slow produce: a stall, not the latch.
            frame(3, 2, 1, TICK_NS / 2, 50_000, false),
            // On time.
            frame(4, 1, 1, fast, 50_000, false),
            // Deep: the last landing bucket.
            frame(5, 6, 6, fast, 50_000, false),
        ];
        for (rec, seen) in cases {
            tally.fold(&rec, Some(seen), &mut carry);
        }
        assert_eq!((tally.late, tally.kept, tally.latch), (3, 2, 1));
        let mut land = [0; LAND];
        land[1] = 1;
        land[2] = 3;
        land[LAND - 1] = 1;
        assert_eq!(tally.land, land);
        assert_eq!(tally.max_wait_ns, 2_400_000);
        let mut merged = Tally::default();
        merged.merge(&tally);
        merged.merge(&tally);
        assert_eq!(
            (merged.latch, merged.land[2], merged.max_wait_ns),
            (2, 6, 2_400_000)
        );
        let mut out = String::new();
        super::body(&mut out, Counts::default(), &merged);
        assert!(
            out.contains(" latch 2 | ") && out.contains(" wait 2.40 ms | land 1:2 2:6 4+:2 | "),
            "{out}"
        );
    }

    /// A shared buffer a test's trace writes into.
    #[derive(Clone, Default)]
    struct Shared(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// F-707: with a trace, each folded record writes one row under the
    /// header, its unknown fields empty.
    #[test]
    fn the_trace_writes_a_row_for_each_folded_frame() {
        let ring = FrameTimingsRing::new(super::RING);
        let probe = Arc::new(Probe::new());
        let mut folder = Folder::new(Arc::clone(&probe));
        let buffer = Shared::default();
        let zero = 100 * TICK_NS;
        folder.trace = Some(Trace::new(Box::new(buffer.clone()), zero));
        // Frame 1: paced, at its floor, moved, its reading probed.
        let t = zero + 10 * TICK_NS;
        let slot = probe.slot(1);
        slot.target_ns.store(t, Ordering::Relaxed);
        slot.sample_ns.store(t + 2 * TICK_NS, Ordering::Relaxed);
        slot.visited.store(0, Ordering::Relaxed);
        slot.moved.store(true, Ordering::Relaxed);
        slot.events.store(
            Events {
                probe: 1,
                wake: 2,
                ..Events::NONE
            }
            .pack(),
            Ordering::Relaxed,
        );
        slot.frame_id.store(1, Ordering::Release);
        let mut rec = paced(record(1, t + 3 * TICK_NS), 2, 2);
        rec.link_target = t + TICK_NS;
        rec.glass_ns = t + 3 * TICK_NS;
        let called = rec.link_target - 2_000_000;
        rec.stamps_ns[FrameStage::ProduceStart.index()] = called - 2_000_000;
        rec.stamps_ns[FrameStage::Published.index()] = called - 1_500_000;
        rec.stamps_ns[FrameStage::Acquired.index()] = called - 1_000_000;
        rec.stamps_ns[FrameStage::PresentCalled.index()] = called;
        ring.commit(rec);
        // Frame 2: untimed, unpaced, no build seen.
        let mut untimed = record(2, t + 4 * TICK_NS);
        untimed.presented_source = PresentedSource::PresentCallLowerBound;
        untimed.kind = None;
        ring.commit(untimed);
        assert_eq!(folder.scan(&ring, &mut Tally::default(), true), 2);
        let text = String::from_utf8(buffer.0.lock().expect("buffer").clone()).expect("utf-8");
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows[0], TRACE_HEADER);
        assert_eq!(rows.len(), 3, "{text}");
        let columns = TRACE_HEADER.split(',').count();
        assert!(
            rows.iter().all(|row| row.split(',').count() == columns),
            "{text}"
        );
        assert_eq!(
            rows[1],
            "1,108.333,83.333,3,2,1,2,16666.7,1,,1,0,1,0,0,2,0,0,0,500.0,2000.0,2000.0,Animation,1,\
             ,,,,,,,,,0,0,0,0,0"
        );
        assert_eq!(
            rows[2],
            "2,,116.667,,,,,,,,,,,,,,,,,,1000.0,2000.0,,0,,,,,,,,,,,,,,"
        );
    }

    /// F-807: a frame's row names the lone tick its build applied (its leg
    /// by the long leg's names, its time on the readout's clock), what the
    /// pacer read it with, and the rule-4 counts that reading moved.
    #[test]
    fn the_trace_names_the_lone_tick_and_what_the_pacer_read_with() {
        let ring = FrameTimingsRing::new(super::RING);
        let probe = Arc::new(Probe::new());
        let mut folder = Folder::new(Arc::clone(&probe));
        let buffer = Shared::default();
        let zero = 100 * TICK_NS;
        folder.trace = Some(Trace::new(Box::new(buffer.clone()), zero));
        let t = zero + 10 * TICK_NS;
        let slot = probe.slot(1);
        slot.target_ns.store(t, Ordering::Relaxed);
        let tick = lone::Tick {
            seq: 9,
            leg: 2,
            at: Duration::from_millis(75),
        };
        slot.tick.store(tick.pack(), Ordering::Relaxed);
        let context = ReadingContext {
            after_idle: true,
            lead: LeadCause::AfterIdle,
            lowest: Some(1),
            recheck: Some(RecheckState::Done),
            unconfirmed: Some((2, Some(RecheckState::Armed { last: false }))),
        };
        slot.context
            .store(Context(context).pack(), Ordering::Relaxed);
        let lowest = Lowest {
            restore: 1,
            check_dropped: 2,
            ..Lowest::default()
        };
        slot.lowest.store(lowest.pack(), Ordering::Relaxed);
        slot.frame_id.store(1, Ordering::Release);
        ring.commit(paced(record(1, t + 3 * TICK_NS), 2, 2));
        assert_eq!(folder.scan(&ring, &mut Tally::default(), true), 1);
        let text = String::from_utf8(buffer.0.lock().expect("buffer").clone()).expect("utf-8");
        let row: Vec<&str> = text.lines().nth(1).expect("a row").split(',').collect();
        let header: Vec<&str> = TRACE_HEADER.split(',').collect();
        assert_eq!(row.len(), header.len(), "{text}");
        let tail = 14;
        assert_eq!(
            header[header.len() - tail..],
            [
                "tick",
                "leg",
                "tick_ms",
                "after_idle",
                "lead",
                "lowest",
                "recheck",
                "unconfirmed",
                "unconfirmed_recheck",
                "restore",
                "confirm",
                "shallow_held",
                "shallow_dropped",
                "check_dropped"
            ]
        );
        assert_eq!(
            row[row.len() - tail..],
            [
                "9",
                "1hz-j150",
                "75.000",
                "1",
                "after-idle",
                "1",
                "done",
                "2",
                "armed",
                "1",
                "0",
                "0",
                "0",
                "2"
            ]
        );
    }

    const SLOTS_PLUS_64: u64 = super::SLOTS as u64 + 64;
}
