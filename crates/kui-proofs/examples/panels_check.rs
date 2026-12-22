//! The open and save panels' window check (host-seam note §4 (e)): a window
//! that shows open sheets (or free-standing panels) and writes what
//! happens, with the times, the window's frame count, the panel's
//! main-thread time and how the panels were ended, to a record file. It
//! ends with a `verdict` line, also when the run returns an error: `pass`
//! (exit 0), `fail` (exit 1), `eye` (exit 2: the twice arm, when only the
//! owner's eye can decide) or `inconclusive` (exit 3: the case the arm
//! checks did not come up; repeat it). An unknown `KUI_PANELS_ARM` (only
//! unset or `pick`, `twice`, `close`, `idle`, `free` are taken), or a
//! `KUI_PANELS_TWICE_GAP` that is not a whole number of ticks from 1 to
//! 240, prints what is taken and exits 64 before any window opens.
//!
//! ```text
//! cargo run -p kui-proofs --release --example panels_check
//! KUI_PANELS_ARM=twice cargo run -p kui-proofs --release --example panels_check
//! KUI_PANELS_ARM=twice KUI_PANELS_TWICE_GAP=20 cargo run -p kui-proofs --release --example panels_check
//! KUI_PANELS_ARM=close cargo run -p kui-proofs --release --example panels_check
//! KUI_PANELS_ARM=idle  cargo run -p kui-proofs --release --example panels_check
//! KUI_PANELS_ARM=free  cargo run -p kui-proofs --release --example panels_check
//! ```
//!
//! The record is `panels_check.record.txt` beside the executable, or the
//! file `KUI_PANELS_RECORD` names, appended to one line per step: `t_ms`
//! (since the process started), `unix_ms`, `frames` (the window's presents
//! so far) and what happened: `start pid=<pid> arm=<arm>`, `setup`,
//! `waiting-key` and `key gained ms=<ms>` (the sheet arms, below),
//! `replaced <n> tick=<tick>` (the twice arm's second also `gap=<ticks>
//! gap_ms=<ms>`), `open answered n=<picks>`, `save answered some=<bool>`,
//! `<panel> failed <error>`, `grid ...`, `idle ...`, `free ...`,
//! `close pending=<bool>`, `exit ...`, `ends ...`, `losses ...`,
//! `verdict pass|fail|eye|inconclusive`.
//! Each answer line carries `show_us=<µs>` (the main thread's time for the
//! latest panel shown: its make and show) and `first_show_us=<µs>` (the
//! run's first panel, apart: the named exception, AppKit loading the panel
//! service), then `job_us=<µs>`, `job_max_us=<µs>` and `jobs=<n>` (every
//! main host job's run: the latest, the longest, how many; a panel's show
//! is a job, so once one has shown the longest is at least its show,
//! usually the first's), all from kui-host's main-job table
//! (`main_job_times`, its `metrics`). The paths
//! picked are not written; their count is.
//!
//! **`ends`** (kui-host's `panel_ends`, read on the main thread after the
//! run, and at the twice arm's orphan read): `at_close` (sheets a close
//! answered `Lost` and ended before the window hid), `after_hide` (ended by
//! a close only once the window had hidden), `at_removal` (ended by the
//! removal's backstop), `ended`, `settled` (ended panels whose completion
//! has run since; `unsettled = ended - settled`), `queued` (sheets an end
//! found queued behind another) and `queued_left` (of those, ones
//! `cancel:` left queued, which the end ended through their window).
//!
//! **Key first** (the sheet arms: pick, twice, close, idle): the window's
//! title says to click it, and the arm writes `waiting-key`, then asks its
//! first sheet only once the window has gained key (kui-host's
//! `focus_losses().gained`), writing `key gained ms=<ms waited>`; the
//! feed and the idle read start then too. An app launched from a process
//! in the background is not made active (macOS's cooperative activation):
//! an unattended run starts the binary from an app bundle with `open`,
//! which makes it active, or needs a click on the window at the
//! `waiting-key` line. With no key in 30 s the arm asks no sheet, and an arm
//! that ends before its window gained key is `inconclusive` (3), whatever
//! else it read but the run's own error (`fail`, 1). The gain is counted
//! where the loss is tagged, so a runner that no longer passes its events
//! there reads as no key in every run, clicked or not.
//!
//! **`losses`** (kui-host's `focus_losses`, read on the main thread after
//! the run): `own_sheet` (the window's losses of key the host tagged as
//! taken by its own sheet, B-pop1), `other`, `gained` and `sent`. The window
//! has key as its first sheet shows (key first), so every arm but free fails
//! with `own_sheet=0` (the runner did not tag the loss, or tagged it for
//! another window; a run where the window lost key before its sheet
//! showed, the owner having clicked away, fails too: repeat it). The free
//! arm fails with `own_sheet` above 0: a free-standing panel is not the
//! window's. `sent` counts the losses the host sent as a window's sheet
//! left with key away from it and the window (F-876): every arm fails with
//! `sent` above 0, since each sheet ends in the foreground (picked,
//! cancelled, or closed with its window), unless the owner switched apps
//! while one showed: repeat it then.
//!
//! The pick, twice and close arms feed the window at 240 Hz (a bar moves),
//! so frames run at the display's rate throughout; the idle and free arms
//! have no feed.
//!
//! **The arms** (window runs, announced first, screen unlocked; the
//! manager runs them, 10 to 60 s each, with the cue in the panel's own
//! text; `target/b5/WINDOW-RUN.md` has the owner's lines):
//! 1. **pick** (the default): an open sheet attaches to the window, its
//!    text saying to wait; after one second a second open request replaces
//!    it (`replaced 1`): the first sheet goes and the second attaches, its
//!    text the cue ("pick any file"). Pick a file: `open answered n=1`, and
//!    no answer for the first. The save sheet follows at once, asked from
//!    the open's answer: click Save (the name is `kui-panels-check.txt`;
//!    nothing is written): `save answered some=true` (`save failed busy`
//!    would mean a sheet asked as another goes was refused). Then quit
//!    (⌘Q). Passes when the open answered at least one path and the save
//!    a path; an empty answer (Cancel, Escape) fails.
//! 2. **twice**: as pick, but the sheet is replaced twice inside the first
//!    one's dismissal (ticks 240 and 240 + the gap, `KUI_PANELS_TWICE_GAP`
//!    ticks, default 10: 42 ms): the middle sheet is begun while the first
//!    animates out, so AppKit queues it, and it is ended while still
//!    queued. When the gap is too short, the second replace's cancel
//!    reaches the middle sheet's job before it runs, and the sheet is
//!    dropped unbegun: `twice ends ... began=false`, from the panels the
//!    table ended since the first replace (2: the middle sheet had begun
//!    and its cancel ended it; 1: only the first sheet was ended); sweep
//!    the gap up until `queued >= 1`. Its text says `ORPHAN`: it must never stay
//!    up (a flash as AppKit shows it at once is no orphan). One second
//!    after the second replace, `twice ends ...` reads the ends, and the
//!    verdict follows them, in this order:
//!    - `queued=0`: the case did not come up (AppKit showed the middle
//!      sheet at once, or its cancel caught it before it ran: `ended`
//!      tells which), `inconclusive` (3);
//!    - more `unsettled` than `queued`: a sheet shows that nobody waits
//!      for, `fail` (1);
//!    - `queued_left >= 1` or `unsettled > 0`: `cancel:` left the sheet
//!      queued, or a queued sheet's completion has not run, and only the
//!      eye tells an orphan apart, `eye` (2: passes only if no ORPHAN
//!      sheet stayed up);
//!    - else `cancel:` alone ended the queued sheet and its completion
//!      ran, `pass` (0).
//!
//!    Pick a file in the last sheet (an empty answer fails), then quit. A
//!    quit by a signal once the read has run needs no pick, so the arm
//!    repeats unattended (`kill -TERM <pid>` once the `twice ends` line is
//!    written), sweeping the gap until `queued >= 1`.
//! 3. **close**: the open sheet's text says to quit without picking. Quit
//!    (⌘Q; unattended, `kill -TERM <pid>`, the pid from the `start` line,
//!    once the `setup` line is written): the
//!    sheet goes with the window. Fails unless the close answered it
//!    `Lost` and ended it before the window hid (`at_close=1
//!    after_hide=0 at_removal=0`), and the window never saw a pick
//!    (`open answered`).
//! 4. **idle**: no feed: the window is idle while the sheet is up. Keep the
//!    pointer on the sheet; after ten seconds pick a file (or quit: the
//!    read needs no pick, so the arm also runs unattended, `kill -TERM`
//!    once the `idle frames=` line is written). The read is fixed: from
//!    key + 1 s (`idle read from`, after the sheet's attach) to key + 6 s,
//!    on a thread of its own, the window may present at most
//!    [`IDLE_FRAMES_ALLOWED`] frames and wake at most [`IDLE_WAKES_ALLOWED`]
//!    times (pre-registered: a late attach event, the key-window change, a
//!    stray pointer or modifier event; a steady stream from a sheet would
//!    be at least 60 a second, 300 over the read). `idle frames=<n>
//!    wakes=<n> ms=<n> within=<bool>`; fails when over; `inconclusive`
//!    when the sheet was answered (picked, or refused) before the read
//!    ended.
//! 5. **free**: a free-standing panel from the app scope's host handle
//!    (`run_scoped`, `LaunchCx::host`), asked from a plain thread: pick a
//!    file (`free open answered n=1`; an empty answer fails); a second free
//!    panel follows, its text saying to quit without picking: quit (⌘Q, or
//!    `kill -TERM`). The exit hook reads that panel's future: passes when
//!    it answered `Lost` (the stop ended it) and the first answered a pick.
//!
//! **The unattended read** (bar 6, "pacing back on time"): in the feed
//! arms, a `grid` line reads 2 s of frame records after each phase: `show`
//! (from key: the first sheet's show), `replace` (each replacement),
//! `ended` (each answer): `grid phase=<p> done=<bool> frames=<n>
//! period_us=<µs> off_grid=<m>`, where `off_grid` counts the frames whose
//! target is not one period after the one before: 0 when the pacer is on
//! its grid. A read the next phase cuts short is written first, with
//! `done=false`: a quick answer erases no read.

use std::fs::OpenOptions;
use std::future::Future;
use std::io::Write as _;
use std::path::PathBuf;
use std::pin::pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kui_app::{
    ExitCx, ExitReason, FrameProbe, LaunchCx, SetupCx, WindowCounts, WindowOptions, run_scoped,
};
use kui_core::cells::Local;
use kui_core::host::{HostCall, HostError, OpenPanel, SavePanel};
use kui_core::inbox::{Inbox, Tail};
use kui_core::phase::{Body, Marks, PaintCx, Rd, StateId, Untracked, lane};
use kui_core::remote::{Remote, Reply};
use kui_frame::timings::FrameTimings;
use kui_host::app::host_seam::{
    HostFuture, HostHandle, PanelEnds, focus_losses, main_job_times, panel_ends,
};
use kui_records::Paint;
use kui_types::files::{Opened, Saved};
use kui_types::{Color, Size};

/// The first open sheet's text in the pick and twice arms: replaced.
const WAIT_CUE: &str = "KUI panels check: wait; this sheet is replaced in one second";
/// The twice arm's middle sheet, ended while AppKit still queues it.
const ORPHAN_CUE: &str = "KUI panels check: ORPHAN if this sheet stays up until you press \
     Cancel. If it does, say so, then press Cancel";
/// The last open sheet's text in the pick and twice arms: the cue.
const PICK_CUE: &str = "KUI panels check: pick any file";
/// The open sheet's text in the close arm: the cue.
const CLOSE_CUE: &str = "KUI panels check: quit now (Command-Q); do not pick";
/// The open sheet's text in the idle arm: the cue.
const IDLE_CUE: &str =
    "KUI panels check: keep the pointer on this sheet, wait ten seconds, then pick any file";
/// The free arm's first panel: the cue.
const FREE_PICK_CUE: &str = "KUI panels check (free panel): pick any file";
/// The free arm's second panel: the cue.
const FREE_QUIT_CUE: &str = "KUI panels check (free panel): quit now (Command-Q); do not pick";
/// The save sheet's name.
const SAVE_NAME: &str = "kui-panels-check.txt";
/// The feed tick of the first replacement (pick and twice arms): 1 s.
const REPLACE_TICK: u64 = 240;
/// The twice arm's ticks from the first replacement to the second, unless
/// `KUI_PANELS_TWICE_GAP` names others: 42 ms, inside the first sheet's
/// dismissal (about 250 ms).
const TWICE_GAP_DEFAULT: u64 = 10;
/// The largest `KUI_PANELS_TWICE_GAP`: 1 s.
const TWICE_GAP_MAX: u64 = 240;
/// The twice arm's orphan read: this many ticks (1 s) after the second
/// replacement.
const ORPHAN_READ_AFTER: u64 = 240;
/// How long a grid read lasts.
const GRID_NS: u64 = 2_000_000_000;
/// The feed's period: 240 Hz.
const FEED: Duration = Duration::from_micros(4_167);
/// The free arm asks its first panel this long after setup, once the
/// window has opened in front.
const FREE_AFTER: Duration = Duration::from_millis(500);
/// The idle arm's read starts this long after key (its sheet's ask), past
/// the sheet's attach.
const IDLE_FROM: Duration = Duration::from_secs(1);
/// The idle arm's read ends this long after key: a fixed 5 s read.
const IDLE_UNTIL: Duration = Duration::from_secs(6);
/// How long a sheet arm waits for the window to gain key before its first
/// sheet: past it, the arm is inconclusive.
const KEY_WAIT: Duration = Duration::from_secs(30);
/// How often the wait for key reads the host's count.
const KEY_POLL: Duration = Duration::from_millis(5);
/// The idle arm's pre-registered allowance: frames presented over the
/// read.
const IDLE_FRAMES_ALLOWED: u64 = 2;
/// The idle arm's pre-registered allowance: the window loop's wakes over
/// the read.
const IDLE_WAKES_ALLOWED: u64 = 6;
/// The arm names `KUI_PANELS_ARM` takes (unset is `pick`).
const ARMS: &str = "pick, twice, close, idle, free";
/// The exit code of a setting not taken (an unknown arm, a gap out of
/// range): `EX_USAGE`.
const USAGE: u8 = 64;

/// When the process started.
static STARTED: OnceLock<Instant> = OnceLock::new();
/// The window's counts, once it is set up (the record's `frames`).
static COUNTS: OnceLock<Arc<WindowCounts>> = OnceLock::new();
/// The idle arm's sheet was answered (picked, or refused).
static IDLE_ANSWERED: AtomicBool = AtomicBool::new(false);
/// A sheet arm's window gained key, and its first sheet was asked for.
static KEY_GAINED: AtomicBool = AtomicBool::new(false);
/// The twice arm's orphan read: the ends 1 s after the second replace.
static TWICE_READ: OnceLock<PanelEnds> = OnceLock::new();
/// The twice arm's gap (`KUI_PANELS_TWICE_GAP`), once read.
static TWICE_GAP: OnceLock<u64> = OnceLock::new();
/// The panels ended before the first replacement (the twice arm's
/// `began` reads the rise from here).
static ENDED_BEFORE_REPLACE: OnceLock<u64> = OnceLock::new();
/// Why the run ended (the exit hook's).
static EXIT_REASON: OnceLock<ExitReason> = OnceLock::new();
/// What the arm saw that its verdict needs.
static MARKS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
/// Why the arm failed, as it happened.
static FAILS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Why the arm could not decide: the case it checks did not come up.
static UNSURE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The arm this run checks (`KUI_PANELS_ARM`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    Pick,
    Twice,
    Close,
    Idle,
    Free,
}

impl Arm {
    /// The arm `KUI_PANELS_ARM` names: unset is `pick`; any other value
    /// than an arm's name is returned as the error.
    fn from_env() -> Result<Self, String> {
        let Some(value) = std::env::var_os("KUI_PANELS_ARM") else {
            return Ok(Self::Pick);
        };
        match value.to_str() {
            Some("pick") => Ok(Self::Pick),
            Some("twice") => Ok(Self::Twice),
            Some("close") => Ok(Self::Close),
            Some("idle") => Ok(Self::Idle),
            Some("free") => Ok(Self::Free),
            _ => Err(value.to_string_lossy().into_owned()),
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Twice => "twice",
            Self::Close => "close",
            Self::Idle => "idle",
            Self::Free => "free",
        }
    }

    /// The window's title: the sheet arms ask for a click (key first).
    const fn title(self) -> &'static str {
        match self {
            Self::Free => "kui: panels check",
            Self::Pick | Self::Twice | Self::Close | Self::Idle => {
                "kui: panels check: click this window"
            }
        }
    }

    /// A feed moves the bar at 240 Hz.
    const fn fed(self) -> bool {
        matches!(self, Self::Pick | Self::Twice | Self::Close)
    }

    /// The sheet asked at setup, if any.
    const fn first_cue(self) -> Option<&'static str> {
        match self {
            Self::Pick | Self::Twice => Some(WAIT_CUE),
            Self::Close => Some(CLOSE_CUE),
            Self::Idle => Some(IDLE_CUE),
            Self::Free => None,
        }
    }

    /// The replacement at `index`, if any: at which tick, with which text.
    fn replacement(self, index: usize) -> Option<(u64, &'static str)> {
        match (self, index) {
            (Self::Pick, 0) => Some((REPLACE_TICK, PICK_CUE)),
            (Self::Twice, 0) => Some((REPLACE_TICK, ORPHAN_CUE)),
            (Self::Twice, 1) => Some((REPLACE_TICK + twice_gap(), PICK_CUE)),
            _ => None,
        }
    }

    /// The marks a pass needs.
    const fn needs(self) -> &'static [&'static str] {
        match self {
            Self::Pick => &["open-ready", "save-ready"],
            Self::Twice => &["open-ready"],
            Self::Close => &[],
            Self::Idle => &["idle-within"],
            Self::Free => &["free-picked", "free-quit-lost"],
        }
    }
}

/// The twice arm's gap: ticks from the first replacement to the second.
fn twice_gap() -> u64 {
    TWICE_GAP.get().copied().unwrap_or(TWICE_GAP_DEFAULT)
}

/// The gap `KUI_PANELS_TWICE_GAP` names: unset is the default; anything
/// but a whole number from 1 to [`TWICE_GAP_MAX`] is returned as the error.
fn twice_gap_from_env() -> Result<u64, String> {
    let Some(value) = std::env::var_os("KUI_PANELS_TWICE_GAP") else {
        return Ok(TWICE_GAP_DEFAULT);
    };
    value
        .to_str()
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|gap| (1..=TWICE_GAP_MAX).contains(gap))
        .ok_or_else(|| value.to_string_lossy().into_owned())
}

/// The record file.
fn record_path() -> PathBuf {
    if let Some(path) = std::env::var_os("KUI_PANELS_RECORD") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    exe.parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("panels_check.record.txt")
}

/// Append one line to the record (and stderr): the times, the frame count
/// and `what`.
fn record(what: &str) {
    let t_ms = STARTED.get().map_or(0, |at| at.elapsed().as_millis());
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let frames = COUNTS.get().map_or(0, |counts| counts.frames());
    let line = format!("t_ms={t_ms} unix_ms={unix_ms} frames={frames} {what}\n");
    eprint!("panels_check: {line}");
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(record_path())
    {
        // One write: the threads' lines never mix.
        let _ = file.write_all(line.as_bytes());
    }
}

/// Note `what` for the verdict.
fn mark(what: &'static str) {
    MARKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(what);
}

/// Fail the arm: record why.
fn fail(why: String) {
    record(&format!("fail {why}"));
    FAILS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(why);
}

/// The arm cannot decide: record why.
fn unsure(why: String) {
    record(&format!("inconclusive {why}"));
    UNSURE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(why);
}

/// The panel times in kui-host's main-job table (`metrics`, which this
/// check gets through kui-app's): `show_us` and `first_show_us`, the
/// panels' make and show; `job_us`, `job_max_us` and `jobs`, every main
/// job's run.
fn show_times() -> String {
    let times = main_job_times();
    format!(
        "show_us={} first_show_us={} job_us={} job_max_us={} jobs={}",
        times.latest_panel_us,
        times.first_panel_us,
        times.job_latest_us,
        times.job_max_us,
        times.jobs
    )
}

/// How the panels were ended so far (kui-host's `panel_ends`).
fn ends() -> String {
    let ends = panel_ends();
    format!(
        "at_close={} after_hide={} at_removal={} ended={} settled={} unsettled={} queued={} queued_left={}",
        ends.at_close,
        ends.after_hide,
        ends.at_removal,
        ends.ended,
        ends.settled,
        ends.ended.saturating_sub(ends.settled),
        ends.queued,
        ends.queued_left
    )
}

/// An error's record word.
fn word(error: &impl std::fmt::Debug) -> String {
    format!("{error:?}").to_lowercase()
}

/// A grid read of 2 s of frame records, fed by the frame probe.
#[derive(Default)]
struct Grid {
    /// What the read follows; `None` while not reading.
    phase: Option<&'static str>,
    /// The read's first target, and the last one seen.
    from: Option<u64>,
    last: u64,
    period: u64,
    frames: u64,
    off_grid: u64,
}

impl Grid {
    /// Start a read for `phase` at the next frame. A read in progress is
    /// written first, cut short (`done=false`): a quick answer erases none.
    fn arm(&mut self, phase: &'static str) {
        self.write(false);
        *self = Self {
            phase: Some(phase),
            ..Self::default()
        };
    }

    /// Write the read in progress, cut short (the window closes).
    fn finish(&mut self) {
        self.write(false);
        *self = Self::default();
    }

    fn write(&self, done: bool) {
        if let Some(phase) = self.phase {
            record(&format!(
                "grid phase={phase} done={done} frames={} period_us={} off_grid={}",
                self.frames,
                self.period / 1_000,
                self.off_grid
            ));
        }
    }

    /// One presented frame's record; the read's line once 2 s have passed.
    fn frame(&mut self, timings: &FrameTimings) {
        if self.phase.is_none() || timings.link_target == 0 {
            return;
        }
        let target = timings.link_target;
        let Some(from) = self.from else {
            self.from = Some(target);
            self.last = target;
            self.period = timings.native_period_ns;
            self.frames = 1;
            return;
        };
        let gap = target.saturating_sub(self.last);
        let period = self.period.max(1);
        // Within a tenth of a period of one period.
        if gap.abs_diff(period) * 10 > period {
            self.off_grid += 1;
        }
        self.last = target;
        self.frames += 1;
        if target.saturating_sub(from) >= GRID_NS {
            self.write(true);
            *self = Self::default();
        }
    }
}

kui_core::state! {
    /// The panels' calls and what they answered.
    struct Check {
        picked: Local<Remote<Opened, HostError>>,
        open: Untracked<HostCall<Opened>>,
        saved: Local<Remote<Saved, HostError>>,
        save: Untracked<HostCall<Saved>>,
        tick: Local<u64>,
        arm: Untracked<Arm>,
        /// The pick arm shows the save sheet after the open one.
        then_save: Untracked<bool>,
        /// The replacements made so far.
        replaced: Untracked<usize>,
        /// The twice arm's orphan read is still to come.
        orphan_read: Untracked<bool>,
        grid: Untracked<Arc<Mutex<Grid>>>,
    }
}

/// Start a grid read for `phase` (the feed arms only).
fn arm_grid(check: &mut Check, phase: &'static str) {
    if check.arm.get_mut().fed() {
        check
            .grid
            .get_mut()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .arm(phase);
    }
}

/// The idle arm's read, on a thread of its own: the window's frames and
/// wakes from key + 1 s to key + 6 s, with the sheet up throughout.
fn idle_read(counts: &WindowCounts) {
    thread::sleep(IDLE_FROM);
    let from = Instant::now();
    let (frames0, wakes0) = (counts.frames(), counts.wakes());
    record(&format!("idle read from frames={frames0} wakes={wakes0}"));
    thread::sleep(IDLE_UNTIL.saturating_sub(IDLE_FROM));
    let frames = counts.frames().saturating_sub(frames0);
    let wakes = counts.wakes().saturating_sub(wakes0);
    let within = frames <= IDLE_FRAMES_ALLOWED && wakes <= IDLE_WAKES_ALLOWED;
    record(&format!(
        "idle frames={frames} wakes={wakes} ms={} allowed_frames={IDLE_FRAMES_ALLOWED} \
         allowed_wakes={IDLE_WAKES_ALLOWED} within={within}",
        from.elapsed().as_millis()
    ));
    if IDLE_ANSWERED.load(Ordering::Relaxed) {
        unsure(
            "idle: the sheet was answered before the read ended (pick after ten seconds)"
                .to_owned(),
        );
    } else if within {
        mark("idle-within");
    } else {
        fail(format!(
            "idle: {frames} frames and {wakes} wakes with a sheet up, over the allowance"
        ));
    }
}

/// How many files the user picked: none for a Cancel.
fn picks(opened: &Opened) -> usize {
    match opened {
        Opened::Files(files) => files.files.len(),
        Opened::Cancelled => 0,
    }
}

fn on_open(check: &mut Check, marks: &mut Marks, reply: &mut Reply<Opened, HostError>) {
    reply.apply(&mut check.picked, marks);
    let arm = *check.arm.get_mut();
    match check.picked.current() {
        Remote::Ready { value, .. } => {
            record(&format!(
                "open answered n={} {}",
                picks(value),
                show_times()
            ));
            if arm == Arm::Close {
                fail("close: the sheet answered a pick, not Lost".to_owned());
            } else if picks(value) > 0 {
                mark("open-ready");
            } else if matches!(arm, Arm::Pick | Arm::Twice) {
                fail(format!("{}: the open answered nothing picked", arm.name()));
            }
        }
        Remote::Failed { error, .. } => {
            record(&format!("open failed {} {}", word(error), show_times()));
        }
        Remote::Idle | Remote::Pending { .. } => return,
    }
    match arm {
        Arm::Idle => IDLE_ANSWERED.store(true, Ordering::Relaxed),
        Arm::Twice => record(&format!("twice answered ends {}", ends())),
        Arm::Pick | Arm::Close | Arm::Free => {}
    }
    arm_grid(check, "ended");
    if std::mem::take(check.then_save.get_mut()) {
        let save = SavePanel::new().named(SAVE_NAME);
        if let Err(refused) = check.save.get_mut().start(&mut check.saved, marks, save) {
            record(&format!("save refused {refused:?}"));
        }
    }
}

fn on_save(check: &mut Check, marks: &mut Marks, reply: &mut Reply<Saved, HostError>) {
    reply.apply(&mut check.saved, marks);
    match check.saved.current() {
        Remote::Ready { value, .. } => {
            record(&format!(
                "save answered some={} {}",
                matches!(value, Saved::File(_)),
                show_times()
            ));
            if matches!(value, Saved::File(_)) {
                mark("save-ready");
            } else {
                fail("pick: the save answered nothing picked".to_owned());
            }
        }
        Remote::Failed { error, .. } => {
            record(&format!("save failed {} {}", word(error), show_times()));
        }
        Remote::Idle | Remote::Pending { .. } => return,
    }
    arm_grid(check, "ended");
}

/// A feed tick: the bar moves; the replacements and the twice arm's orphan
/// read come at their ticks, one per step (a replacement's request reaches
/// the host before the next one starts).
fn on_tick(check: &mut Check, marks: &mut Marks, tick: &mut u64) {
    let tick = *tick;
    check.tick.set(marks, tick);
    let arm = *check.arm.get_mut();
    let done = *check.replaced.get_mut();
    if let Some((at, cue)) = arm.replacement(done)
        && tick >= at
    {
        *check.replaced.get_mut() = done + 1;
        if done == 0 {
            let _ = ENDED_BEFORE_REPLACE.set(panel_ends().ended);
        }
        // The twice arm's second replace names its gap.
        let gap = if arm == Arm::Twice && done == 1 {
            let gap = twice_gap();
            format!(" gap={gap} gap_ms={}", gap * 4_167 / 1_000)
        } else {
            String::new()
        };
        let panel = OpenPanel::files().titled(cue);
        match check.open.get_mut().start(&mut check.picked, marks, panel) {
            Ok(_) => record(&format!("replaced {} tick={tick}{gap}", done + 1)),
            Err(refused) => record(&format!("replace {} refused {refused:?}{gap}", done + 1)),
        }
        arm_grid(check, "replace");
        return;
    }
    if arm == Arm::Twice
        && tick >= REPLACE_TICK + twice_gap() + ORPHAN_READ_AFTER
        && std::mem::take(check.orphan_read.get_mut())
    {
        let read = panel_ends();
        let _ = TWICE_READ.set(read);
        // The first replace's cancel ended the first sheet; the second's
        // ended the middle one only if its job had run (a cancel ends
        // only a panel showing; one not yet begun is dropped unrun).
        let since = read
            .ended
            .saturating_sub(ENDED_BEFORE_REPLACE.get().copied().unwrap_or(0));
        record(&format!(
            "twice ends tick={tick} gap={} began={} ended_since_replace={since} {} reads={}",
            twice_gap(),
            since >= 2,
            ends(),
            twice_outcome(&read).1
        ));
    }
}

/// The twice arm's verdict from its orphan read, in the doc's order: the
/// exit code and why.
fn twice_outcome(read: &PanelEnds) -> (u8, String) {
    let unsettled = read.ended.saturating_sub(read.settled);
    if read.queued == 0 {
        (3, format!("queued=0 ended={}", read.ended))
    } else if unsettled > read.queued {
        (
            1,
            format!(
                "unsettled={unsettled} > queued={}: a sheet shows that nobody waits for",
                read.queued
            ),
        )
    } else if read.queued_left >= 1 || unsettled > 0 {
        (
            2,
            format!(
                "queued={} queued_left={} unsettled={unsettled}: passes only if no ORPHAN \
                 sheet stayed up",
                read.queued, read.queued_left
            ),
        )
    } else {
        (
            0,
            format!(
                "queued={}: cancel: alone ended it, its completion ran",
                read.queued
            ),
        )
    }
}

/// A bar that follows the feed, so each tick paints.
struct Bar {
    st: StateId<Check>,
}

impl Body for Bar {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let tick = *rd.local(&rd.state(self.st).tick);
        let left = 20.0 + (tick % 400) as f32;
        cx.fill_rect(
            [left, 40.0, left + 12.0, 120.0],
            Paint::Literal(Color::rgb(90, 200, 120)),
        );
    }
}

/// The app scope: the host handle, and the free arm's second panel, up at
/// quit, whose answer the exit hook reads.
struct Scope {
    host: HostHandle,
    quit_panel: Mutex<Option<HostFuture<Opened>>>,
}

/// Wakes the thread that waits ([`block_on`]).
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait on this (plain) thread for `future`.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        thread::park();
    }
}

/// The free arm's thread: a free-standing panel to pick from, then one to
/// quit with, its future left in the scope for the exit hook. The first is
/// asked once the window has opened and taken focus, so it shows in front.
fn free_panels(scope: &Scope) {
    thread::sleep(FREE_AFTER);
    match block_on(scope.host.request(OpenPanel::files().titled(FREE_PICK_CUE))) {
        Ok(opened) => {
            record(&format!(
                "free open answered n={} {}",
                picks(&opened),
                show_times()
            ));
            if picks(&opened) == 0 {
                fail("free: the open answered nothing picked".to_owned());
            } else {
                mark("free-picked");
            }
        }
        Err(error) => {
            record(&format!(
                "free open failed {} {}",
                word(&error),
                show_times()
            ));
            return;
        }
    }
    let quit = scope.host.request(OpenPanel::files().titled(FREE_QUIT_CUE));
    *scope
        .quit_panel
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(quit);
    record("free quit panel asked");
}

/// The exit hook: why the run ends, and the free arm's second panel's
/// answer (the stop answered it before the hook ran).
fn on_exit(scope: &Scope, cx: &mut ExitCx<'_>) {
    let _ = EXIT_REASON.set(cx.reason());
    record(&format!(
        "exit reason={:?} clean={}",
        cx.reason(),
        cx.closed_cleanly()
    ));
    let quit = scope
        .quit_panel
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(quit) = quit {
        match cx.wait(quit, Duration::from_millis(100)) {
            Some(Err(HostError::Lost)) => {
                record("free quit answered lost");
                mark("free-quit-lost");
            }
            Some(Ok(opened)) => record(&format!("free quit answered n={}", picks(&opened))),
            Some(Err(error)) => record(&format!("free quit failed {}", word(&error))),
            None => record("free quit unanswered"),
        }
    }
}

/// The arm's verdict, from what it saw and how the panels were ended (and
/// the run's error, if it returned one): written as the record's last
/// line, and returned as the exit code (fail 1, inconclusive 3, eye 2,
/// pass 0, in that order of precedence; a sheet arm that ended before its
/// window gained key is inconclusive ahead of any fail but the error).
fn verdict(arm: Arm, error: Option<String>) -> ExitCode {
    let read = panel_ends();
    record(&format!("ends {}", ends()));
    let losses = focus_losses();
    record(&format!(
        "losses own_sheet={} other={} gained={} sent={}",
        losses.own_sheet, losses.other, losses.gained, losses.sent
    ));
    let marks = MARKS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut fails = FAILS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut unsure = UNSURE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut eye = None;
    let errored = error.is_some();
    if let Some(error) = error {
        fails.insert(0, format!("error={error}"));
    }
    // The twice arm, quit by a signal once its read has run, needs no pick
    // (an unattended repeat).
    let unattended = arm == Arm::Twice
        && EXIT_REASON.get() == Some(&ExitReason::Signal)
        && TWICE_READ.get().is_some();
    for need in arm.needs() {
        if marks.contains(need) || (unattended && *need == "open-ready") {
            continue;
        }
        fails.push(format!("missing {need}"));
    }
    if arm == Arm::Close && (read.at_close, read.after_hide, read.at_removal) != (1, 0, 0) {
        fails.push(format!(
            "close: the sheet must answer Lost and end before the window hides \
             (at_close=1 after_hide=0 at_removal=0; got {} {} {})",
            read.at_close, read.after_hide, read.at_removal
        ));
    }
    if arm == Arm::Free {
        if losses.own_sheet != 0 {
            fails.push(format!(
                "free: a loss of key was tagged as the window's own sheet's \
                 (own_sheet={})",
                losses.own_sheet
            ));
        }
    } else if losses.own_sheet == 0 {
        fails.push(format!(
            "the window's loss of key to its sheet was not tagged \
             (own_sheet=0 other={})",
            losses.other
        ));
    }
    if losses.sent != 0 {
        fails.push(format!(
            "a sheet left with key away from its window (sent={}): AppKit's \
             key read is wrong, or the owner switched apps while a sheet \
             showed (repeat without)",
            losses.sent
        ));
    }
    if arm == Arm::Twice {
        match TWICE_READ.get().map(twice_outcome) {
            None => fails.push("missing the orphan read (quit before it)".to_owned()),
            Some((1, why)) => fails.push(format!("twice: {why}")),
            Some((2, why)) => eye = Some(why),
            Some((3, why)) => unsure.push(why),
            Some(_) => {}
        }
    }
    let keyless = arm.first_cue().is_some() && !KEY_GAINED.load(Ordering::Relaxed);
    let (word, code, why) = if keyless && !errored {
        // No sheet was asked: nothing else the arm read applies.
        (
            "inconclusive",
            3,
            "the arm ended before a gain of key was counted: launch it with `open` \
             or click its window; if it had key, the runner no longer passes its \
             events to tag_focus_loss"
                .to_owned(),
        )
    } else if !fails.is_empty() {
        ("fail", 1, fails.join("; "))
    } else if !unsure.is_empty() {
        ("inconclusive", 3, unsure.join("; "))
    } else if let Some(why) = eye {
        ("eye", 2, why)
    } else {
        ("pass", 0, String::new())
    };
    let line = format!("verdict {word} arm={} {why}", arm.name());
    record(line.trim_end());
    ExitCode::from(code)
}

/// The window gained key (a sheet arm): ask the first sheet.
fn on_key(check: &mut Check, marks: &mut Marks, _: &mut u64) {
    let Some(cue) = check.arm.get_mut().first_cue() else {
        return;
    };
    arm_grid(check, "show");
    let panel = OpenPanel::files().titled(cue);
    if let Err(refused) = check
        .open
        .get_mut()
        .try_start(&mut check.picked, marks, panel)
    {
        record(&format!("open refused {refused:?}"));
    }
}

/// A sheet arm's wait for key, on a thread of its own: once the window has
/// gained key, `key` asks the first sheet and `then` starts what follows
/// it (the feed, the idle read); with no key in [`KEY_WAIT`], neither.
fn wait_for_key(key: impl FnOnce(), then: impl FnOnce()) {
    let from = Instant::now();
    record("waiting-key");
    while focus_losses().gained == 0 {
        if from.elapsed() >= KEY_WAIT {
            unsure(format!(
                "no gain of key counted in {} s: no sheet asked",
                KEY_WAIT.as_secs()
            ));
            return;
        }
        thread::sleep(KEY_POLL);
    }
    KEY_GAINED.store(true, Ordering::Relaxed);
    record(&format!("key gained ms={}", from.elapsed().as_millis()));
    key();
    then();
}

/// The window's setup: the panels' calls, the frame probe's grid, the close
/// handler; for a sheet arm, the wait for key, which asks the first sheet
/// and starts the feed (the feed arms) or the idle read; the free arm's
/// thread.
fn setup(cx: &mut SetupCx<'_>, scope: &Arc<Scope>, arm: Arm, feed_stop: Arc<AtomicBool>) -> Bar {
    let counts = cx.counts();
    let _ = COUNTS.set(Arc::clone(&counts));
    let grid = Arc::new(Mutex::new(Grid::default()));
    let (open, open_replies) = cx.host_call::<Opened>();
    let (save, save_replies) = cx.host_call::<Saved>();
    let (feed_inbox, feed) = Inbox::new(
        cx.changes(),
        8,
        Tail(|tail: &mut u64, new: &mut u64| {
            *tail = *new;
            true
        }),
    );
    let st = cx.insert_state(|cx| Check {
        picked: cx.local(Remote::Idle),
        open: Untracked::new(open),
        saved: cx.local(Remote::Idle),
        save: Untracked::new(save),
        tick: cx.local(0),
        arm: Untracked::new(arm),
        then_save: Untracked::new(arm == Arm::Pick),
        replaced: Untracked::new(0),
        orphan_read: Untracked::new(arm == Arm::Twice),
        grid: Untracked::new(Arc::clone(&grid)),
    });
    cx.own_inbox(open_replies, st, on_open);
    cx.own_inbox(save_replies, st, on_save);
    cx.own_inbox(feed_inbox, st, on_tick);
    let probe_grid = Arc::clone(&grid);
    cx.set_frame_probe(FrameProbe {
        before: Box::new(|_, _, _, _, _| {}),
        after: Box::new(|_, _, _| {}),
        presented: None,
        paced: None,
        timings: Some(Box::new(move |timings: &FrameTimings| {
            probe_grid
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .frame(timings);
        })),
    });
    let (key_inbox, key) = Inbox::new(
        cx.changes(),
        1,
        Tail(|tail: &mut u64, new: &mut u64| {
            *tail = *new;
            true
        }),
    );
    cx.own_inbox(key_inbox, st, on_key);
    cx.on_close(move |lease| {
        let (pending, ready) = lease.state(st).map_or((false, false), |check| {
            let picked = check.picked.get(lease);
            (picked.is_pending(), matches!(picked, Remote::Ready { .. }))
        });
        grid.lock().unwrap_or_else(PoisonError::into_inner).finish();
        record(&format!(
            "close pending={pending} ready={ready} {}",
            show_times()
        ));
    });
    // Before the threads, whose lines follow it.
    record("setup");
    if arm.first_cue().is_some() {
        let moving = arm.fed();
        let idle = arm == Arm::Idle;
        let counts = Arc::clone(&counts);
        thread::Builder::new()
            .name("panels-key".to_owned())
            .spawn(move || {
                wait_for_key(
                    || {
                        if key.try_push(1).is_err() {
                            record("the window closed as it gained key: no sheet asked");
                        }
                    },
                    || {
                        if idle {
                            idle_read(&counts);
                        } else if moving {
                            let mut tick = 0_u64;
                            while !feed_stop.load(Ordering::Relaxed) {
                                tick += 1;
                                if feed.try_push(tick).is_err() {
                                    return;
                                }
                                thread::sleep(FEED);
                            }
                        }
                    },
                );
            })
            .expect("the key thread");
    } else {
        drop((key, feed, feed_stop));
    }
    if arm == Arm::Free {
        let scope = Arc::clone(scope);
        thread::Builder::new()
            .name("panels-free".to_owned())
            .spawn(move || free_panels(&scope))
            .expect("the free thread");
    }
    Bar { st }
}

fn main() -> ExitCode {
    let _ = STARTED.set(Instant::now());
    let arm = match Arm::from_env() {
        Ok(arm) => arm,
        Err(unknown) => {
            record(&format!(
                "error unknown KUI_PANELS_ARM={unknown:?}; accepted: unset (pick), {ARMS}"
            ));
            return ExitCode::from(USAGE);
        }
    };
    match twice_gap_from_env() {
        Ok(gap) => {
            let _ = TWICE_GAP.set(gap);
        }
        Err(bad) => {
            record(&format!(
                "error KUI_PANELS_TWICE_GAP={bad:?} not taken; accepted: unset \
                 ({TWICE_GAP_DEFAULT}) or whole ticks 1 to {TWICE_GAP_MAX}"
            ));
            return ExitCode::from(USAGE);
        }
    }
    record(&format!(
        "start pid={} arm={} twice_gap={}",
        std::process::id(),
        arm.name(),
        twice_gap()
    ));
    let options = WindowOptions {
        title: arm.title().to_owned(),
        size: Size::new(640.0, 420.0),
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let feed_stop = Arc::clone(&stop);
    let ran = run_scoped(
        options,
        |launch: &mut LaunchCx<'_>| Scope {
            host: launch.host().clone(),
            quit_panel: Mutex::new(None),
        },
        move |cx: &mut SetupCx<'_>, scope: &Arc<Scope>| setup(cx, scope, arm, feed_stop),
        |scope: Arc<Scope>, cx: &mut ExitCx<'_>| on_exit(&scope, cx),
    );
    stop.store(true, Ordering::Relaxed);
    let error = ran.err().map(|error| {
        record(&format!("error {error}"));
        error.to_string()
    });
    verdict(arm, error)
}
