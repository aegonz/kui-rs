//! One GPU-heavy test section at a time on the machine.
//!
//! A machine has one GPU, and test processes from several checkouts run
//! beside each other: a floor's steps, a lane's checks, a second session's
//! tests. A process's own locks order its own tests only. When several
//! processes ran long passes at once (fragment passes of 100 ms and more),
//! the GPU restarted, and every process with work on it lost command
//! buffers, other apps' included. A [`GpuSection`] holds an advisory lock
//! on one file from a test's heavy submit until its GPU work is done, so
//! such passes run one at a time. The file is the same for every process
//! that does not set [`LOCK_ENV`]: [`DEFAULT_PATH`], fixed rather than in
//! the temp directory, which differs between processes started with
//! different `TMPDIR`s.
//!
//! The lock is the file's `flock` ([`File::lock`]): the kernel drops it
//! when the file closes, on the section's drop, an unwind, or the
//! process's end, killed or not. A process holds it once: a section taken
//! while another of the same process holds it shares that hold, so a test
//! never waits for itself; the process's own locks order its own tests.
//!
//! # A stopped or gone holder
//!
//! The holder writes its pid and start time into the file once it has the
//! lock, and empties it before it lets go: `<pid> <start>` on the first
//! line, the start as `ps -o lstart=` reads it in the holder's own locale
//! and zone, and the same start read in the C locale and UTC on the second.
//! A waiter reads a holder that wrote a second line in the C locale and
//! UTC, whatever its own locale and zone. A holder of an older build wrote
//! the first line only, and a waiter reads it in its own locale and zone,
//! as that build's waiters read every holder (they read the first line
//! only). So a waiter of either build reads a live holder of either build
//! as running when the two share a locale and zone, and a waiter of this
//! build reads a holder of this build so whatever either's.
//!
//! A waiter polls every [`POLL`]; while the lock is taken it reads who
//! holds it, and goes on at once, without the lock, when that process is
//! stopped or gone. A quiet fence stops every KUI test process for a
//! window: a stopped process submits nothing more, and what it submitted is
//! one short pass. A gone one (its pid ended, or names another process now)
//! left a record the kernel's lock no longer backs; that is read twice, a
//! poll apart, since a holder that took the lock that instant has not
//! written itself yet. The waiter then remembers that holder and never
//! waits for it again. A wait that counts [`WAIT`] awake goes on too: the
//! backstop.
//!
//! # Turns
//!
//! A `flock` is not fair: a process whose tests take sections back to back
//! lets go for microseconds between them, and a waiter that tries every
//! [`POLL`] would hardly ever find it free, so it would wait for that
//! process's whole run (past [`WAIT`], it would run beside it). So a waiter
//! writes its pid into the file beside the lock (`<lock>.waiting`) at each
//! poll, as the last step before its sleep, and a process that takes the
//! lock afresh while another's pid was written there within [`YIELD`] first
//! waits, at most [`YIELD`], until the waiter has taken it (the waiter then
//! removes its pid): the waiter's next try, a [`POLL`] after its write,
//! finds the lock free. A turn that went unused for all of [`YIELD`] (the
//! waiter is stopped or gone, was late, or its file's time is ahead of the
//! clock) removes the entry it was given for, unless the waiter wrote it
//! again meanwhile: a waiter that still waits writes it again at its next
//! poll, and nobody waits for one that does not.
//!
//! The files are plain files a test process creates: a symbolic link at
//! either path makes the section go on without the lock rather than write
//! through it.
//!
//! Each go-on past the machine's lock (the file [`lock_path`] names)
//! writes one `GPU-LOCK(kui-test-support):` line on the process's stderr,
//! past the test harness's capture, so every run records it. It is a
//! warning: it never fails a test, and never passes one. A section on
//! another lock file writes none: its caller reads
//! [`GpuSection::went_on`].
//!
//! # The sections' record
//!
//! With [`SECTIONS_ENV`] naming a file, each section appends one line when
//! it ends, `pid start end locked held_ns what`: its start and end in ticks
//! of a clock every process shares, `locked` 1 (or 0 for a section that
//! went on without the lock), how long it held, and its name. [`sections`]
//! reads them, and [`overlaps`] counts sections that ran at once.

use std::fs::{File, OpenOptions};
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::child;

/// The lock file when [`LOCK_ENV`] is unset or empty.
pub const DEFAULT_PATH: &str = "/tmp/kui-gpu-tests.lock";

/// Names another lock file. Every process that must take turns has to name
/// the same one.
pub const LOCK_ENV: &str = "KUI_GPU_TEST_LOCK";

/// Names a file each section appends its line to (see the module's doc).
pub const SECTIONS_ENV: &str = "KUI_GPU_TEST_SECTIONS";

/// How often a waiter tries the lock and reads who holds it.
pub const POLL: Duration = Duration::from_millis(50);

/// The longest a waiter waits for a holder that runs, counted awake: the
/// backstop after which it goes on without the lock.
pub const WAIT: Duration = Duration::from_mins(2);

/// The most one poll's gap counts: a waiter stopped itself (a quiet fence)
/// does not spend its [`WAIT`] while it is stopped.
const GAP: Duration = Duration::from_millis(250);

/// A waiter's turn: how long a fresh take waits for a recent waiter.
///
/// A recent waiter wrote itself beside the lock within this time (see the
/// module's doc). It is three of a waiter's polls, so a waiter whose next
/// try comes up to two polls late (a slow `ps`, a loaded machine) still has
/// its turn.
pub const YIELD: Duration = Duration::from_millis(150);

/// The process that held the lock, as it wrote itself into the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// Its pid.
    pub pid: u32,
    /// When it started, as `ps -o lstart=` reads it in the holder's own
    /// locale and zone (`?` when it could not be read): a pid used again
    /// names another process. The record's first line, which every build
    /// writes and reads.
    pub start: String,
    /// The same start read in the C locale and UTC, whatever the holder's
    /// own locale variables (`LANG`, `LC_ALL`, `LC_TIME`) and `TZ`: the
    /// record's second line. `None` for a holder of an older build, which
    /// writes the first line only.
    pub fixed: Option<String>,
}

/// Why a section runs without the lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WentOn {
    /// The holder is stopped.
    Stopped(Holder),
    /// The holder is gone: its pid ended, or names another process now.
    Gone(Holder),
    /// This process went on past the holder before.
    Remembered(Holder),
    /// The wait counted [`WAIT`] (or the caller's bound) awake.
    Waited(Duration),
    /// The lock file could not be opened or locked.
    Unlockable(String),
}

/// A GPU-heavy test section: holds the machine's lock (or went on without
/// it, see [`Self::went_on`]) until it drops.
#[must_use = "the section ends when this drops"]
#[derive(Debug)]
pub struct GpuSection {
    /// The lock file this process holds for it ([`OWNED`]); `None` when
    /// the section went on without the lock.
    path: Option<PathBuf>,
    went_on: Option<WentOn>,
    start: u64,
    since: Instant,
    what: String,
}

/// The lock files this process holds, each with how many of its sections
/// share the hold.
static OWNED: Mutex<Vec<Owned>> = Mutex::new(Vec::new());

#[derive(Debug)]
struct Owned {
    path: PathBuf,
    file: File,
    sections: u32,
}

fn owned() -> std::sync::MutexGuard<'static, Vec<Owned>> {
    OWNED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A section sharing this process's hold on `path`, if it has one.
fn share(path: &Path, what: &str) -> Option<GpuSection> {
    let mut owned = owned();
    let hold = owned.iter_mut().find(|hold| hold.path == path)?;
    hold.sections += 1;
    Some(GpuSection {
        path: Some(path.to_owned()),
        went_on: None,
        start: ticks(),
        since: Instant::now(),
        what: what.to_owned(),
    })
}

impl GpuSection {
    /// Whether the section holds the lock.
    pub const fn locked(&self) -> bool {
        self.path.is_some()
    }

    /// Why the section runs without the lock; `None` when it holds it.
    pub const fn went_on(&self) -> Option<&WentOn> {
        self.went_on.as_ref()
    }
}

impl Drop for GpuSection {
    fn drop(&mut self) {
        // Read before the lock goes, so the next holder's start is later.
        let end = ticks();
        if let Some(path) = std::env::var_os(SECTIONS_ENV).filter(|path| !path.is_empty()) {
            let line = format!(
                "{} {} {end} {} {} {}\n",
                std::process::id(),
                self.start,
                u8::from(self.path.is_some()),
                self.since.elapsed().as_nanos(),
                words(&self.what)
            );
            // One write of one short line to a file opened to append:
            // lines from several processes do not interleave.
            if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = log.write_all(line.as_bytes());
            }
        }
        let Some(path) = self.path.take() else {
            return;
        };
        let mut owned = owned();
        let Some(at) = owned.iter().position(|hold| hold.path == path) else {
            return;
        };
        owned[at].sections -= 1;
        if owned[at].sections == 0 {
            let hold = owned.swap_remove(at);
            let _ = hold.file.set_len(0);
            let _ = hold.file.unlock();
        }
    }
}

/// Take the machine's GPU section ([`LOCK_ENV`] or [`DEFAULT_PATH`]),
/// waiting at most [`WAIT`] awake for a holder that runs. `what` names the
/// section in a `GPU-LOCK` line.
pub fn hold(what: &str) -> GpuSection {
    hold_at(&lock_path(), what, WAIT)
}

/// [`hold`] on the lock file at `path`, waiting at most `wait` awake for a
/// holder that runs.
pub fn hold_at(path: &Path, what: &str, wait: Duration) -> GpuSection {
    // Read before any lock: the holder's record is written the moment it
    // holds, never after a `ps` call.
    let _ = (own_start(Clock::Own), own_start(Clock::Fixed));
    if let Some(shared) = share(path, what) {
        return shared;
    }
    let waiting = waiting_path(path);
    if [path, waiting.as_path()].into_iter().any(is_link) {
        return went_on(
            path,
            what,
            WentOn::Unlockable("it or the file beside it is a symbolic link".to_owned()),
        );
    }
    let yielding = Instant::now();
    let given = entry(&waiting);
    while waited_for(&waiting) && yielding.elapsed() < YIELD {
        std::thread::sleep(POLL / 5);
    }
    if yielding.elapsed() >= YIELD && given.is_some() && entry(&waiting) == given {
        // The whole turn went unused, and the waiter has not written
        // itself again since: the entry no longer costs each take a turn.
        let _ = std::fs::remove_file(&waiting);
    }
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => {
            return went_on(path, what, WentOn::Unlockable(error.to_string()));
        }
    };
    let mut counted = Duration::ZERO;
    let mut last = Instant::now();
    // A gone holder read on the last poll: the record may predate the
    // holder that has the lock now.
    let mut gone: Option<Holder> = None;
    loop {
        // Another thread of this process may have taken it meanwhile.
        if let Some(shared) = share(path, what) {
            return shared;
        }
        match file.try_lock() {
            Ok(()) => {
                write_holder(&file);
                // Another waiter may write itself between the read and the
                // removal; it loses that entry, and writes it again at its
                // next poll.
                if std::fs::read_to_string(&waiting)
                    .is_ok_and(|pid| pid.trim() == std::process::id().to_string())
                {
                    let _ = std::fs::remove_file(&waiting);
                }
                owned().push(Owned {
                    path: path.to_owned(),
                    file,
                    sections: 1,
                });
                return GpuSection {
                    path: Some(path.to_owned()),
                    went_on: None,
                    start: ticks(),
                    since: Instant::now(),
                    what: what.to_owned(),
                };
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => {
                return went_on(path, what, WentOn::Unlockable(error.to_string()));
            }
        }
        if let Some(holder) = read_holder(path) {
            if passed().contains(&holder) {
                return went_on(path, what, WentOn::Remembered(holder));
            }
            match state_of(&holder) {
                State::Stopped => {
                    pass(&holder);
                    return went_on(path, what, WentOn::Stopped(holder));
                }
                State::Gone if gone.as_ref() == Some(&holder) => {
                    pass(&holder);
                    return went_on(path, what, WentOn::Gone(holder));
                }
                State::Gone => gone = Some(holder),
                State::Runs => gone = None,
            }
        } else {
            gone = None;
        }
        if counted >= wait {
            return went_on(path, what, WentOn::Waited(counted));
        }
        // Last before the sleep, so the next try comes a poll after it,
        // well inside a holder's turn ([`YIELD`]).
        let _ = std::fs::write(&waiting, std::process::id().to_string());
        std::thread::sleep(POLL);
        let now = Instant::now();
        counted += now.duration_since(last).min(GAP);
        last = now;
    }
}

/// The file beside the lock at `path` a waiter writes its pid into.
fn waiting_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".waiting");
    PathBuf::from(name)
}

/// Whether `path` is a symbolic link.
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// The waiting file's entry, its pid and when it was written; `None` while
/// there is none.
fn entry(waiting: &Path) -> Option<(String, std::time::SystemTime)> {
    let at = std::fs::metadata(waiting).ok()?.modified().ok()?;
    Some((std::fs::read_to_string(waiting).ok()?, at))
}

/// Whether another process wrote itself into `waiting` within [`YIELD`].
fn waited_for(waiting: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(waiting) else {
        return false;
    };
    // A time ahead of the clock is a write this instant.
    let recent = meta
        .modified()
        .is_ok_and(|at| !at.elapsed().is_ok_and(|since| since >= YIELD));
    recent
        && std::fs::read_to_string(waiting)
            .is_ok_and(|pid| pid.trim() != std::process::id().to_string())
}

/// The lock file: [`LOCK_ENV`], or [`DEFAULT_PATH`].
pub fn lock_path() -> PathBuf {
    std::env::var_os(LOCK_ENV)
        .filter(|path| !path.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_PATH), PathBuf::from)
}

/// A section without the lock, after its `GPU-LOCK` line.
fn went_on(path: &Path, what: &str, why: WentOn) -> GpuSection {
    let reason = match &why {
        WentOn::Stopped(holder) => format!("its holder {} is stopped", named(holder)),
        WentOn::Gone(holder) => format!("its holder {} is gone", named(holder)),
        WentOn::Remembered(holder) => {
            format!("its holder {} was passed before", named(holder))
        }
        WentOn::Waited(counted) => format!("waited {:.1} s awake", counted.as_secs_f64()),
        WentOn::Unlockable(error) => format!("the lock file cannot be locked: {error}"),
    };
    // Past the capture: libtest captures `eprintln!`, not the handle.
    if path == lock_path() {
        let _ = writeln!(
            std::io::stderr(),
            "GPU-LOCK(kui-test-support): {what}: went on without {}: {reason}",
            path.display()
        );
    }
    GpuSection {
        path: None,
        went_on: Some(why),
        start: ticks(),
        since: Instant::now(),
        what: what.to_owned(),
    }
}

fn named(holder: &Holder) -> String {
    format!("pid {} (started {})", holder.pid, holder.start)
}

/// Write this process into the locked `file`: its pid and start in its
/// own locale and zone on the first line (all an older build's waiter
/// reads), its start in the C locale and UTC on the second.
fn write_holder(file: &File) {
    let line = format!(
        "{} {}\n{}\n",
        std::process::id(),
        own_start(Clock::Own),
        own_start(Clock::Fixed)
    );
    let mut file = file;
    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.write_all(line.as_bytes());
}

/// The holder the lock file at `path` names; `None` while it names none
/// (a holder that has not written itself yet, or the file emptied).
fn read_holder(path: &Path) -> Option<Holder> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_holder(&text)
}

fn parse_holder(text: &str) -> Option<Holder> {
    let mut lines = text.lines();
    let (pid, start) = lines.next()?.split_once(' ')?;
    Some(Holder {
        pid: pid.parse().ok()?,
        start: words(start),
        fixed: lines.next().map(words).filter(|fixed| !fixed.is_empty()),
    })
}

/// `text`'s words, one space apart.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// This process's start, as `ps -o lstart=` reads it in `clock`'s locale
/// and zone; `?` without one.
fn own_start(clock: Clock) -> &'static str {
    static OWN: OnceLock<String> = OnceLock::new();
    static FIXED: OnceLock<String> = OnceLock::new();
    let start = match clock {
        Clock::Own => &OWN,
        Clock::Fixed => &FIXED,
    };
    start.get_or_init(|| {
        ps_in(std::process::id(), "lstart=", clock)
            .map(|start| words(&start))
            .filter(|start| !start.is_empty())
            .unwrap_or_else(|| "?".to_owned())
    })
}

/// The locale and zone a `ps` call reads a start time in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    /// The C locale and UTC: the same text in every process, whatever its
    /// own locale and zone. The record's second line.
    Fixed,
    /// This process's own: the record's first line, all a holder of an
    /// older build writes.
    Own,
}

/// `ps -o <columns> -p <pid>`'s output in `clock`'s locale and zone;
/// `None` when `ps` did not run, or could not write what it read. Not
/// through a pipe: a long-lived child of another thread could hold it open
/// ([`child::output`]).
fn ps_in(pid: u32, columns: &str, clock: Clock) -> Option<String> {
    let mut command = std::process::Command::new("ps");
    command.args(["-o", columns, "-p", &pid.to_string()]);
    if clock == Clock::Fixed {
        command.env("LC_ALL", "C").env("TZ", "UTC0");
    }
    let output = child::output(&mut command).ok()?;
    // `ps` exits 1, with no output, for a pid it does not find. No output
    // and any other end says nothing: the temp directory may be full.
    if output.stdout.is_empty() && output.status.code() != Some(1) {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A holder's state, as `ps` reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Runs,
    Stopped,
    Gone,
}

/// `holder`'s state, from one `ps` call: in the C locale and UTC against
/// the start a holder of this build wrote so, else (a holder of an older
/// build, which wrote no second line) in this process's own locale and
/// zone against the start it wrote in its own.
fn state_of(holder: &Holder) -> State {
    let (clock, start) = holder
        .fixed
        .as_deref()
        .map_or((Clock::Own, holder.start.as_str()), |fixed| {
            (Clock::Fixed, fixed)
        });
    // Without `ps` nothing can be told: the holder may run.
    ps_in(holder.pid, "stat=,lstart=", clock).map_or(State::Runs, |line| state_in(start, &line))
}

/// The state `ps -o stat=,lstart=`'s `line` gives a holder that wrote its
/// start as `start`.
fn state_in(start_written: &str, line: &str) -> State {
    let Some((flags, start)) = line.trim().split_once(char::is_whitespace) else {
        return if line.trim().is_empty() {
            State::Gone
        } else {
            State::Runs
        };
    };
    if start_written != "?" && words(start) != start_written {
        State::Gone
    } else if flags.contains('T') {
        State::Stopped
    } else {
        State::Runs
    }
}

/// The holders this process went on past.
static PASSED: Mutex<Vec<Holder>> = Mutex::new(Vec::new());

fn passed() -> Vec<Holder> {
    PASSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn pass(holder: &Holder) {
    PASSED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(holder.clone());
}

/// Ticks of a clock every process on the machine shares.
#[cfg(target_os = "macos")]
fn ticks() -> u64 {
    unsafe extern "C" {
        safe fn mach_absolute_time() -> u64;
    }
    mach_absolute_time()
}

/// Ticks of a clock every process on the machine shares.
#[cfg(not(target_os = "macos"))]
fn ticks() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64)
}

/// One section's line in the [`SECTIONS_ENV`] record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// The process that ran it.
    pub pid: u32,
    /// Its start, in ticks.
    pub start: u64,
    /// Its end, in ticks.
    pub end: u64,
    /// Whether it held the lock.
    pub locked: bool,
    /// How long it held.
    pub held: Duration,
    /// Its name.
    pub what: String,
}

/// The sections a [`SECTIONS_ENV`] record holds; lines it cannot read are
/// left out.
pub fn sections(record: &str) -> Vec<Section> {
    record
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some(Section {
                pid: fields.next()?.parse().ok()?,
                start: fields.next()?.parse().ok()?,
                end: fields.next()?.parse().ok()?,
                locked: fields.next()? == "1",
                held: Duration::from_nanos(fields.next()?.parse().ok()?),
                what: fields.collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

/// The pairs of sections of two processes that ran at once.
pub fn overlaps(sections: &[Section]) -> usize {
    let mut sorted: Vec<&Section> = sections.iter().collect();
    sorted.sort_unstable_by_key(|section| (section.start, section.end));
    let mut count = 0;
    for (index, section) in sorted.iter().enumerate() {
        for later in &sorted[index + 1..] {
            if later.start >= section.end {
                break;
            }
            if later.pid != section.pid {
                count += 1;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    /// A C-locale `ps -o lstart=` start (`Thu Dec 17 13:49:00 2026`) as
    /// seconds from 1970-01-01 00:00:00 in the zone it was read in.
    fn seconds(start: &str) -> Option<i64> {
        let parts: Vec<&str> = start.split(' ').collect();
        let [_, month, day, time, year] = parts.as_slice() else {
            return None;
        };
        let month = i64::try_from(MONTHS.iter().position(|name| name == month)?).ok()? + 1;
        let (day, year): (i64, i64) = (day.parse().ok()?, year.parse().ok()?);
        let clock: Vec<i64> = time
            .split(':')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let [hours, minutes, secs] = clock.as_slice() else {
            return None;
        };
        // Days from the civil date (H. Hinnant's days_from_civil).
        let year = if month <= 2 { year - 1 } else { year };
        let era = year.div_euclid(400);
        let of_era = year - era * 400;
        let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
        Some(days * 86_400 + hours * 3_600 + minutes * 60 + secs)
    }

    /// This process's start read in the C locale and UTC reads so whatever
    /// its own locale and zone: an English weekday and month, ASCII only,
    /// and 14 hours before the same start read in a zone 14 hours ahead.
    /// Its own start is what `ps` reads in its own locale and zone.
    #[test]
    fn a_fixed_start_reads_in_the_c_locale_and_utc() {
        let start = own_start(Clock::Fixed);
        let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let parts: Vec<&str> = start.split(' ').collect();
        assert!(
            start.is_ascii()
                && parts.len() == 5
                && days.contains(&parts[0])
                && MONTHS.contains(&parts[1]),
            "not a C-locale start: {start:?}"
        );
        let read = |tz: Option<&str>| {
            let mut command = std::process::Command::new("ps");
            command.args(["-o", "lstart=", "-p", &std::process::id().to_string()]);
            if let Some(tz) = tz {
                command.env("LC_ALL", "C").env("TZ", tz);
            }
            let output = child::output(&mut command).expect("ps runs");
            words(&String::from_utf8_lossy(&output.stdout))
        };
        let ahead = read(Some("UTC-14"));
        assert_eq!(
            seconds(&ahead)
                .zip(seconds(start))
                .map(|(ahead, utc)| ahead - utc),
            Some(14 * 3_600),
            "not a UTC start: {start:?}, and {ahead:?} 14 hours ahead"
        );
        assert_eq!(own_start(Clock::Own), read(None), "its own start");
    }

    #[test]
    fn a_start_reads_as_seconds() {
        assert_eq!(seconds("Thu Jan 1 00:00:00 1970"), Some(0));
        assert_eq!(
            seconds("Fri Dec 18 02:58:37 2026").zip(seconds("Thu Dec 17 12:58:37 2026")),
            Some((1_797_562_717, 1_797_512_317)),
            "across a day"
        );
        assert_eq!(
            seconds("Fri Jan 1 13:00:00 2027"),
            seconds("Thu Dec 31 23:00:00 2026").map(|utc| utc + 14 * 3_600),
            "across a year"
        );
        assert_eq!(seconds("Thu Dec 17 12:58 2026"), None);
    }

    #[test]
    fn a_holder_s_state_reads_from_ps() {
        let start = "Wed Dec 16 09:30:12 2026";
        assert_eq!(
            state_in(start, "S    Wed Dec 16 09:30:12 2026"),
            State::Runs
        );
        assert_eq!(
            state_in(start, "T   Wed Dec 16  09:30:12 2026"),
            State::Stopped
        );
        assert_eq!(state_in(start, ""), State::Gone, "no such pid");
        assert_eq!(
            state_in(start, "S Wed Dec 16 10:00:00 2026"),
            State::Gone,
            "the pid names another process now"
        );
        assert_eq!(
            state_in("?", "T Wed Dec 16 10:00:00 2026"),
            State::Stopped,
            "an unknown start trusts the pid"
        );
    }

    #[test]
    fn a_holder_s_record_reads_back() {
        assert_eq!(
            parse_holder("42 Wed Dec 16  09:30:12 2026\nWed Dec 16 14:30:12 2026\n"),
            Some(Holder {
                pid: 42,
                start: "Wed Dec 16 09:30:12 2026".to_owned(),
                fixed: Some("Wed Dec 16 14:30:12 2026".to_owned()),
            }),
            "this build's record: its own start, then the C-locale, UTC one"
        );
        assert_eq!(
            parse_holder("42 Wed Dec 16  09:30:12 2026\n"),
            Some(Holder {
                pid: 42,
                start: "Wed Dec 16 09:30:12 2026".to_owned(),
                fixed: None,
            }),
            "an older build's record: the first line alone"
        );
        assert_eq!(
            parse_holder("42 ?\n\n").and_then(|holder| holder.fixed),
            None,
            "an empty second line"
        );
        assert_eq!(parse_holder(""), None, "an emptied file names no holder");
        assert_eq!(parse_holder("x ?"), None);
    }

    #[test]
    fn overlaps_count_two_processes_at_once_only() {
        let record = "1 0 10 1 10 a\n2 10 20 1 10 b\n1 20 30 1 10 a\n2 25 35 1 10 b c\n\
                      2 26 27 1 1 b\nbad line\n";
        let read = sections(record);
        assert_eq!(read.len(), 5);
        assert_eq!(read[3].what, "b c", "a name of two words");
        assert_eq!(read[4].held, Duration::from_nanos(1));
        // 2's [25, 35) and [26, 27) both overlap 1's [20, 30); 2's own
        // two overlap each other, which is one process, not counted.
        assert_eq!(overlaps(&read), 2);
        assert_eq!(
            overlaps(&sections("1 0 10 1 10 a\n2 10 20 1 10 b\n")),
            0,
            "end to start"
        );
    }
}
