//! The open and save panels' window check (host-seam note §4 (e)): a window
//! that shows an open sheet as it opens and writes what happens, with the
//! times, the window's frame count and the panel's main-thread time, to a
//! record file.
//!
//! ```text
//! cargo run -p kui-proofs --release --example panels_check
//! KUI_PANELS_ARM=close cargo run -p kui-proofs --release --example panels_check
//! ```
//!
//! The record is `panels_check.record.txt` beside the executable, or the
//! file `KUI_PANELS_RECORD` names, appended to one line per step: `t_ms`
//! (since the process started), `unix_ms`, `frames` (the window's presents
//! so far) and what happened: `start pid=<pid> arm=<arm>`, `setup`,
//! `superseded`, `open answered n=<picks>`, `save answered some=<bool>`,
//! `<panel> failed <error>`, `grid ...`, `close pending=<bool>`. Each answer line carries
//! `show_us=<µs>` (the main thread's time for the latest panel shown: its
//! make and show) and `first_show_us=<µs>` (the run's first panel, apart:
//! the named exception, AppKit loading the panel service). The paths
//! picked are not written; their count is.
//!
//! A feed thread changes what the window paints at 240 Hz, so frames run
//! at the display's rate throughout; the window is otherwise idle.
//!
//! **The arms** (window runs, announced first, screen unlocked; the
//! manager runs them, 10 to 15 s each, with the cue in the panel's own
//! text):
//! 1. **pick** (the default): an open sheet attaches to the window, its
//!    text saying to wait; after one second a second open request
//!    supersedes it (`superseded`): the first sheet goes and the second
//!    attaches, its text the cue ("pick any file"). Pick a file: the record
//!    holds `open answered n=1`, and no answer for the first. The save
//!    sheet follows at once, asked from the open's answer: click Save (the
//!    name is `kui-panels-check.txt`; nothing is written): `save answered
//!    some=true` (`save failed busy` would mean a sheet asked as another
//!    goes was refused). Then quit (⌘Q).
//! 2. **close**: the open sheet's text says to quit without picking. Quit
//!    (⌘Q, or `kill -TERM <pid>` from the `start` line, unattended): the
//!    sheet goes with the window, and the record holds no `open answered`
//!    line (its answer is `Lost`, never "nothing picked": `open failed
//!    lost` if the window applied it before it closed, else `close
//!    pending=true`).
//!
//! **The unattended read** (bar 6, "pacing back on time"): after each
//! sheet ends, the `grid` line reads the next 2 s of frame records:
//! `frames=<n> period_us=<µs> off_grid=<m>`, where `off_grid` counts the
//! frames whose target is not one period after the one before: 0 when the
//! pacer is back on its grid.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kui_app::{FrameProbe, SetupCx, WindowCounts, WindowOptions, run};
use kui_core::cells::Local;
use kui_core::host::{HostCall, HostError, OpenPanel, SavePanel};
use kui_core::inbox::{Inbox, Tail};
use kui_core::phase::{Body, Marks, PaintCx, Rd, StateId, Untracked, lane};
use kui_core::remote::{Remote, Reply};
use kui_frame::timings::FrameTimings;
use kui_records::Paint;
use kui_types::{Color, Size};

/// The first open sheet's text in the pick arm: a second open request
/// supersedes it.
const WAIT_CUE: &str = "KUI panels check: wait; this sheet is replaced in one second";
/// The second open sheet's text in the pick arm: the cue.
const PICK_CUE: &str = "KUI panels check: pick any file";
/// The feed tick at which the pick arm supersedes its first sheet: 1 s.
const SUPERSEDE_TICK: u64 = 240;
/// The open sheet's text in the close arm: the cue.
const CLOSE_CUE: &str = "KUI panels check: quit now (Command-Q); do not pick";
/// The save sheet's name.
const SAVE_NAME: &str = "kui-panels-check.txt";
/// How long the grid read lasts after a sheet ends.
const GRID_NS: u64 = 2_000_000_000;
/// The feed's period: 240 Hz.
const FEED: Duration = Duration::from_micros(4_167);

/// When the process started.
static STARTED: OnceLock<Instant> = OnceLock::new();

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
fn record(frames: u64, what: &str) {
    let t_ms = STARTED.get().map_or(0, |at| at.elapsed().as_millis());
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let line = format!("t_ms={t_ms} unix_ms={unix_ms} frames={frames} {what}");
    eprintln!("panels_check: {line}");
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(record_path())
    {
        let _ = writeln!(file, "{line}");
    }
}

/// The panel times kui-host keeps: `show_us` and `first_show_us`.
fn show_times() -> String {
    let times = kui_host::app::host_seam::panel_show_times();
    format!(
        "show_us={} first_show_us={}",
        times.latest_us, times.first_us
    )
}

/// An error's record word.
fn word(error: &kui_core::remote::Failure<HostError>) -> String {
    format!("{error:?}").to_lowercase()
}

/// The 2 s grid read after a sheet ends, fed by the frame records.
#[derive(Default)]
struct Grid {
    /// A sheet ended: read from the next frame on.
    armed: bool,
    /// The read's first target, and the last one seen.
    from: Option<u64>,
    last: u64,
    period: u64,
    frames: u64,
    off_grid: u64,
}

impl Grid {
    /// One presented frame's record; the read's line once 2 s have passed.
    fn frame(&mut self, timings: &FrameTimings, counts: &WindowCounts) {
        if !self.armed || timings.link_target == 0 {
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
            record(
                counts.frames(),
                &format!(
                    "grid frames={} period_us={} off_grid={}",
                    self.frames,
                    period / 1_000,
                    self.off_grid
                ),
            );
            *self = Self::default();
        }
    }
}

kui_core::state! {
    /// The panels' calls and what they answered.
    struct Check {
        picked: Local<Remote<Vec<PathBuf>, HostError>>,
        open: Untracked<HostCall<Vec<PathBuf>>>,
        saved: Local<Remote<Option<PathBuf>, HostError>>,
        save: Untracked<HostCall<Option<PathBuf>>>,
        tick: Local<u64>,
        /// The pick arm shows the save sheet after the open one.
        then_save: Untracked<bool>,
        /// The pick arm supersedes its first open sheet.
        supersede: Untracked<bool>,
        counts: Untracked<Arc<WindowCounts>>,
        grid: Untracked<Arc<Mutex<Grid>>>,
    }
}

/// A sheet ended: the grid read starts at the next frame.
fn sheet_ended(check: &mut Check) {
    let mut grid = check
        .grid
        .get_mut()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *grid = Grid {
        armed: true,
        ..Grid::default()
    };
}

fn on_open(check: &mut Check, marks: &mut Marks, reply: &mut Reply<Vec<PathBuf>, HostError>) {
    reply.apply(&mut check.picked, marks);
    let frames = check.counts.get_mut().frames();
    match check.picked.current() {
        Remote::Ready { value, .. } => {
            record(
                frames,
                &format!("open answered n={} {}", value.len(), show_times()),
            );
        }
        Remote::Failed { error, .. } => {
            record(
                frames,
                &format!("open failed {} {}", word(error), show_times()),
            );
        }
        Remote::Idle | Remote::Pending { .. } => return,
    }
    sheet_ended(check);
    if std::mem::take(check.then_save.get_mut()) {
        let save = SavePanel::new().named(SAVE_NAME);
        if let Err(refused) = check.save.get_mut().start(&mut check.saved, marks, save) {
            record(frames, &format!("save refused {refused:?}"));
        }
    }
}

fn on_save(check: &mut Check, marks: &mut Marks, reply: &mut Reply<Option<PathBuf>, HostError>) {
    reply.apply(&mut check.saved, marks);
    let frames = check.counts.get_mut().frames();
    match check.saved.current() {
        Remote::Ready { value, .. } => record(
            frames,
            &format!("save answered some={} {}", value.is_some(), show_times()),
        ),
        Remote::Failed { error, .. } => {
            record(
                frames,
                &format!("save failed {} {}", word(error), show_times()),
            );
        }
        Remote::Idle | Remote::Pending { .. } => return,
    }
    sheet_ended(check);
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

fn main() -> ExitCode {
    let _ = STARTED.set(Instant::now());
    let close_arm = std::env::var("KUI_PANELS_ARM").is_ok_and(|arm| arm == "close");
    let arm = if close_arm { "close" } else { "pick" };
    record(0, &format!("start pid={} arm={arm}", std::process::id()));
    let options = WindowOptions {
        title: "kui: panels check".to_owned(),
        size: Size::new(640.0, 420.0),
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let feed_stop = Arc::clone(&stop);
    let ran = run(options, move |cx: &mut SetupCx<'_>| {
        let counts = cx.counts();
        let grid = Arc::new(Mutex::new(Grid::default()));
        let (open, open_replies) = cx.host_call::<Vec<PathBuf>>();
        let (save, save_replies) = cx.host_call::<Option<PathBuf>>();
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
            then_save: Untracked::new(!close_arm),
            supersede: Untracked::new(!close_arm),
            counts: Untracked::new(Arc::clone(&counts)),
            grid: Untracked::new(Arc::clone(&grid)),
        });
        cx.own_inbox(open_replies, st, on_open);
        cx.own_inbox(save_replies, st, on_save);
        cx.own_inbox(
            feed_inbox,
            st,
            |check: &mut Check, marks, tick: &mut u64| {
                check.tick.set(marks, *tick);
                if *tick >= SUPERSEDE_TICK && std::mem::take(check.supersede.get_mut()) {
                    let frames = check.counts.get_mut().frames();
                    let panel = OpenPanel::files().titled(PICK_CUE);
                    match check.open.get_mut().start(&mut check.picked, marks, panel) {
                        Ok(_) => record(frames, "superseded"),
                        Err(refused) => record(frames, &format!("supersede refused {refused:?}")),
                    }
                }
            },
        );
        let probe_counts = Arc::clone(&counts);
        cx.set_frame_probe(FrameProbe {
            before: Box::new(|_, _, _, _, _| {}),
            after: Box::new(|_, _, _| {}),
            presented: None,
            timings: Some(Box::new(move |timings: &FrameTimings| {
                grid.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .frame(timings, &probe_counts);
            })),
        });
        let panel = OpenPanel::files().titled(if close_arm { CLOSE_CUE } else { WAIT_CUE });
        let started = cx.update(st, |check, marks| {
            check
                .open
                .get_mut()
                .try_start(&mut check.picked, marks, panel)
        });
        if let Some(Err(refused)) = started {
            record(counts.frames(), &format!("open refused {refused:?}"));
        }
        let close_counts = Arc::clone(&counts);
        cx.on_close(move |lease| {
            let pending = lease
                .state(st)
                .is_some_and(|check| check.picked.get(lease).is_pending());
            record(close_counts.frames(), &format!("close pending={pending}"));
        });
        thread::Builder::new()
            .name("panels-feed".to_owned())
            .spawn(move || {
                let mut tick = 0_u64;
                while !feed_stop.load(Ordering::Relaxed) {
                    tick += 1;
                    if feed.try_push(tick).is_err() {
                        return;
                    }
                    thread::sleep(FEED);
                }
            })
            .expect("the feed thread");
        record(counts.frames(), "setup");
        Bar { st }
    });
    stop.store(true, Ordering::Relaxed);
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            record(0, &format!("error {error}"));
            ExitCode::FAILURE
        }
    }
}
