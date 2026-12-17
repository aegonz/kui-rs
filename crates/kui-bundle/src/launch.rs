//! Launching the bundle, three ways (`--open`, `--run` and the proof record).
//!
//! - **`--open`**: through LaunchServices, as a user's click would: `open -n`,
//!   with `open`'s own `--stdout`, `--stderr`, `--env` and `-W` (`--wait`).
//!   An app started this way has no terminal, `/` as its folder, its own
//!   environment and the role LaunchServices gives it; it is also the
//!   process macOS asks about for privacy grants (Local Network).
//! - **`--run`**: `Contents/MacOS/<exe>` run in the terminal, its stdout and
//!   stderr in view. It has the bundle's id, but the terminal is the
//!   process macOS asks about for privacy grants.
//! - **The proof record** (F-559; `--open --wait --record-assertions`, or
//!   `--launch` for the three): the bundle runs as a user's app would, and a
//!   record shows that the app itself holds no power assertion.
//!   - `open -n -W`. No role pin (no `taskpolicy`, no priority wrapper):
//!     the app runs at the role LaunchServices gives it, and each reading
//!     records `ps -o pri,nice`: `pri` is the app's highest current thread
//!     priority at that moment (boosts included), not the base its role
//!     gives it, so one reading does not prove the role.
//!   - A separate `caffeinate -d` keeps the display awake for the run, so
//!     the app never needs to. It watches the tool's own pid (`-w`), so it
//!     ends with the tool even when a signal kills the tool.
//!   - `pmset -g assertions` is read when the app's pid first appears and
//!     then every few seconds while it runs (`--record-every`). Every
//!     reading is judged: no assertion owned by, or made for, the app's pid.
//!     Its control: each reading must show caffeinate's own
//!     `PreventUserIdleDisplaySleep`, so a reading or a parse that saw
//!     nothing fails instead of passing.
//!   - `open` is waited for on its own thread: between two readings the
//!     tool sleeps on that thread's channel until the next reading is due
//!     or `open` returns, so it never wakes in between.
//!   - The record is written after every reading, with a provisional
//!     verdict, and once more with the final one when the app has exited:
//!     a tool that is killed part way leaves the readings it took. It keeps
//!     a line per reading and the first, the last and any failing reading
//!     whole. Once the app is launched no error ends the tool early: a
//!     reading that cannot be taken stops the readings, and the record says
//!     why (INCONCLUSIVE).

use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::args::Open;
use crate::bundle::Built;
use crate::{Error, signature};

const OPEN: &str = "/usr/bin/open";
const CAFFEINATE: &str = "/usr/bin/caffeinate";
const PMSET: &str = "/usr/bin/pmset";
const PS: &str = "/bin/ps";

/// How long the app may take to appear after `open` starts.
const APPEAR_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the process list is read while waiting for the app.
const POLL: Duration = Duration::from_millis(25);
/// The default time between two readings (`--record-every`).
pub const DEFAULT_EVERY: Duration = Duration::from_secs(5);
/// The longest time between two readings: one day.
///
/// The wait for the next reading adds it to the current `Instant`; a
/// larger one could overflow that.
pub const MAX_EVERY: Duration = Duration::from_hours(24);
/// The assertion `caffeinate -d` holds: the reading's control.
pub const CONTROL_KIND: &str = "PreventUserIdleDisplaySleep";

/// One power assertion from `pmset -g assertions`' "Listed by owning
/// process" section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    /// The pid that owns it.
    pub owner: u32,
    /// Its type, e.g. `PreventUserIdleDisplaySleep`.
    pub kind: String,
    /// The pid it was made for ("Created for PID", "on behalf of Process
    /// ID"), when another process made it.
    pub made_for: Option<u32>,
    /// Its lines, as read.
    pub text: String,
}

/// Reads the assertions owned by processes from a `pmset -g assertions`
/// reading. Lines outside that section (the system-wide counts, the kernel
/// assertions) are skipped.
pub fn parse_assertions(reading: &str) -> Vec<Assertion> {
    let mut found: Vec<Assertion> = Vec::new();
    let mut listed = false;
    for line in reading.lines() {
        if line.trim() == "Listed by owning process:" {
            listed = true;
            continue;
        }
        if !listed {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            listed = false;
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("pid ") {
            let Some(owner) = leading_number(rest) else {
                continue;
            };
            // `pid N(name): [0x..] hh:mm:ss Kind named: "..."`
            let kind = rest
                .split_once("] ")
                .and_then(|(_, after)| after.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_owned();
            found.push(Assertion {
                owner,
                kind,
                made_for: None,
                text: trimmed.to_owned(),
            });
        } else if let Some(last) = found.last_mut() {
            for marker in ["Created for PID: ", "on behalf of Process ID "] {
                if let Some((_, after)) = trimmed.split_once(marker)
                    && let Some(pid) = leading_number(after)
                {
                    last.made_for = Some(pid);
                }
            }
            last.text.push('\n');
            last.text.push_str(trimmed);
        }
    }
    found
}

fn leading_number(text: &str) -> Option<u32> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    text[..end].parse().ok()
}

/// What a reading shows about the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The control is seen and the app holds no assertion.
    Pass,
    /// The app holds an assertion, or the control is missing; the text says
    /// which.
    Fail(String),
    /// No reading could be taken while the app ran; the text says why.
    Inconclusive(String),
}

/// Judges a reading: the app (`app`) must hold no assertion, owned or made
/// for it, and caffeinate (`control`) must be seen holding [`CONTROL_KIND`].
pub fn judge(assertions: &[Assertion], app: u32, control: u32) -> Verdict {
    let held: Vec<&Assertion> = assertions
        .iter()
        .filter(|a| a.owner == app || a.made_for == Some(app))
        .collect();
    let control_seen = assertions
        .iter()
        .any(|a| a.owner == control && a.kind == CONTROL_KIND);
    if !held.is_empty() {
        let kinds: Vec<&str> = held.iter().map(|a| a.kind.as_str()).collect();
        Verdict::Fail(format!(
            "the app (pid {app}) holds {} assertion(s): {}",
            held.len(),
            kinds.join(", ")
        ))
    } else if !control_seen {
        Verdict::Fail(format!(
            "the control is missing: caffeinate (pid {control}) holds no {CONTROL_KIND} in the \
             reading, so the reading proves nothing"
        ))
    } else {
        Verdict::Pass
    }
}

/// Kills and reaps a child however the launch ends.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        // It may have ended already; either way it is reaped.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `path` made absolute against the tool's folder: `open` hands the app
/// `/` as its folder, so a relative output file would not land where the
/// command line meant.
fn absolute(path: &Path) -> Result<PathBuf, Error> {
    std::path::absolute(path).map_err(|e| Error::io(format!("resolving {}", path.display()), e))
}

/// The `open` command that launches `app`: a new instance (`-n`), the output
/// files, `-W` when waited for, the variables, and the app's arguments.
fn open_command(
    app: &Path,
    (stdout, stderr): (Option<&Path>, Option<&Path>),
    wait: bool,
    env: &[(String, String)],
    args: &[String],
) -> Command {
    let mut command = Command::new(OPEN);
    command.arg("-n");
    if wait {
        command.arg("-W");
    }
    if let Some(stdout) = stdout {
        command.arg("--stdout").arg(stdout);
    }
    if let Some(stderr) = stderr {
        command.arg("--stderr").arg(stderr);
    }
    for (name, value) in env {
        command.arg("--env").arg(format!("{name}={value}"));
    }
    command.arg(app);
    if !args.is_empty() {
        command.arg("--args").args(args);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// `--open` without the proof record: launches `built` through
/// LaunchServices and, with `--wait`, waits for it to exit.
pub fn open(
    built: &Built,
    how: &Open,
    env: &[(String, String)],
    args: &[String],
) -> Result<(), Error> {
    let stdout = how.stdout.as_deref().map(absolute).transpose()?;
    let stderr = how.stderr.as_deref().map(absolute).transpose()?;
    let output = open_command(
        &built.app,
        (stdout.as_deref(), stderr.as_deref()),
        how.wait,
        env,
        args,
    )
    .output()
    .map_err(|e| Error::io("running open", e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::Launch(format!(
            "open failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// `--run`: runs the bundle's executable in this terminal, with its stdout
/// and stderr in view, and waits for it. An exit with an error is the
/// tool's error.
pub fn run(built: &Built, env: &[(String, String)], args: &[String]) -> Result<(), Error> {
    let executable = built.executable();
    let status = Command::new(&executable)
        .args(args)
        .envs(env.iter().map(|(name, value)| (name, value)))
        .status()
        .map_err(|e| Error::io(format!("running {}", executable.display()), e))?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Launch(format!(
            "{} exited with an error ({status})",
            executable.display()
        )))
    }
}

/// The pids in `ps -o pid=,comm=` output whose command is `executable`.
fn pids_in(listing: &str, executable: &Path) -> Vec<u32> {
    listing
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
            (Path::new(command.trim()) == executable)
                .then(|| pid.parse().ok())
                .flatten()
        })
        .collect()
}

/// The pids of the processes running `executable`, read from `ps`'s whole
/// process list: before the launch and while the app is looked for.
fn pids_of(executable: &Path) -> Result<Vec<u32>, Error> {
    // `ps` prints whole paths when its output is not a terminal; `-ww`
    // makes sure.
    let output = Command::new(PS)
        .args(["-axww", "-o", "pid=,comm="])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io("running ps", e))?;
    Ok(pids_in(
        &String::from_utf8_lossy(&output.stdout),
        executable,
    ))
}

/// A process's scheduling priority as `ps` reads it: `pri` and `nice`.
///
/// `pri` is the highest current priority among its threads at that moment
/// (boosts included: it moves between reads, so it does not by itself show
/// the role macOS gives the process).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priority {
    /// `ps -o pri`: the highest current thread priority.
    pub pri: i32,
    /// `ps -o nice`: the nice value.
    pub nice: i32,
}

/// The priority in a `ps -o pri=,nice=,comm=` line whose command is
/// `executable`.
///
/// `Ok(None)` when it is another command, or no line (the pid is gone, or
/// reused by another program); an error when the command is `executable`
/// but a number does not read.
pub fn priority_in(listing: &str, executable: &Path) -> Result<Option<Priority>, String> {
    let line = listing.trim();
    let Some((pri, rest)) = line.split_once(char::is_whitespace) else {
        return Ok(None);
    };
    let Some((nice, command)) = rest.trim_start().split_once(char::is_whitespace) else {
        return Ok(None);
    };
    if Path::new(command.trim()) != executable {
        return Ok(None);
    }
    match (pri.parse(), nice.parse()) {
        (Ok(pri), Ok(nice)) => Ok(Some(Priority { pri, nice })),
        _ => Err(format!(
            "ps printed `{line}`, whose priority and nice value do not read"
        )),
    }
}

/// `pid`'s priority while it still runs `executable`, `None` once it does
/// not: one process asked about, not the whole list (about 2 ms against
/// 22 ms for `ps -ax`).
fn app_after(pid: u32, executable: &Path) -> Result<Option<Priority>, Error> {
    let output = Command::new(PS)
        .args(["-ww", "-o", "pri=,nice=,comm=", "-p"])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io("running ps -p", e))?;
    // A pid that is gone prints nothing (and exits 1); a reused one prints
    // another path.
    priority_in(&String::from_utf8_lossy(&output.stdout), executable).map_err(|detail| {
        Error::Tool {
            what: "ps -p".to_owned(),
            detail,
        }
    })
}

fn pmset_reading() -> Result<String, Error> {
    let output = Command::new(PMSET)
        .args(["-g", "assertions"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io("running pmset", e))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One `pmset -g assertions` reading taken during the run.
#[derive(Debug)]
struct Reading {
    /// When it was started, from the start of `open`.
    at: Duration,
    text: String,
    /// The app's priority read once the reading was taken; `None` when
    /// its pid no longer ran the app then.
    app_after: Option<Priority>,
}

impl Reading {
    /// Whether the app's pid was still running once the reading was taken.
    fn app_alive_after(&self) -> bool {
        self.app_after.is_some()
    }
}

/// How `open` ended.
#[derive(Debug)]
struct OpenEnd {
    ok: bool,
    status: String,
    stderr: String,
}

/// What the run saw; filled in as it goes.
#[derive(Debug, Default)]
struct Run {
    app_pid: Option<u32>,
    appeared_after: Option<Duration>,
    readings: Vec<Reading>,
    /// The running code's CDHash, read from the app's pid once the first
    /// reading is in ([`signature::launched_cdhash`]); why it was not read
    /// otherwise. `None` before that.
    launched_cdhash: Option<Result<String, String>>,
    /// Why the search or the readings stopped early, if one did.
    failure: Option<String>,
    /// `None` while `open` still waits.
    open: Option<OpenEnd>,
}

/// The first reading that fails, with its number and time.
fn failing_reading(run: &Run, pid: u32, control: u32) -> Option<String> {
    run.readings.iter().find_map(|reading| {
        match judge(&parse_assertions(&reading.text), pid, control) {
            Verdict::Fail(why) => Some(format!("{why} (reading at {} ms)", reading.at.as_millis())),
            _ => None,
        }
    })
}

/// The run's verdict, once `open` has returned. Every reading is judged, so
/// an assertion the app takes at any time it is read fails the run. A pass
/// also needs one reading taken with the app still running after it, no
/// reading that could not be taken, and `open` ending without an error
/// (one that ended early, killed say, stopped the readings part way).
fn verdict(run: &Run, control: u32) -> Verdict {
    let Some(pid) = run.app_pid else {
        return Verdict::Inconclusive(match (&run.failure, &run.open) {
            (Some(failure), _) => failure.clone(),
            (None, Some(end)) if !end.ok => {
                format!("open failed ({}): {}", end.status, end.stderr.trim())
            }
            // The search ends early only when `open` returned, or on a
            // failure kept above.
            _ => "open returned before the app's pid was seen (the app exited at once)".to_owned(),
        });
    };
    if let Some(why) = failing_reading(run, pid, control) {
        return Verdict::Fail(why);
    }
    if let Some(failure) = &run.failure {
        return Verdict::Inconclusive(failure.clone());
    }
    if let Some(end) = &run.open
        && !end.ok
    {
        return Verdict::Inconclusive(format!(
            "open ended with an error ({}) while the app ran, so the readings stopped: {}",
            end.status,
            end.stderr.trim()
        ));
    }
    if run.readings.iter().any(Reading::app_alive_after) {
        Verdict::Pass
    } else {
        Verdict::Inconclusive(format!(
            "the app (pid {pid}) had exited by the end of the first reading"
        ))
    }
}

/// The verdict line of a record written while `open` still waits: a
/// failing reading, else the reason the search or the readings stopped,
/// else the count so far.
fn provisional(run: &Run, control: u32) -> String {
    let failed = run
        .app_pid
        .and_then(|pid| failing_reading(run, pid, control));
    match (failed, &run.failure) {
        (Some(why), _) => format!("FAIL: {why}; the app has not exited yet"),
        (None, Some(failure)) => format!(
            "INCONCLUSIVE so far: {failure}; waiting for open to return (the final verdict \
             replaces this line)"
        ),
        (None, None) => format!(
            "RUNNING: {} reading(s), none failing; the app has not exited yet (the final \
             verdict replaces this line)",
            run.readings.len()
        ),
    }
}

/// The proof record's fixed facts.
struct Header<'a> {
    app: &'a Path,
    /// The bundle's CDHash, as signed.
    signed_cdhash: &'a str,
    started: u64,
    control: u32,
    every: Option<Duration>,
    stdout: &'a Path,
    stderr: &'a Path,
    env: &'a [(String, String)],
    args: &'a [String],
}

/// `--open --wait --record-assertions` (`--launch`): launches `built` as
/// F-559's proof run and writes the record beside it.
///
/// `every` is the time between readings; zero takes the first reading
/// only. The app's output goes to the `--stdout` and `--stderr` files, or to
/// `<Name>.stdout.txt` and `<Name>.stderr.txt` beside the record.
/// `signed_cdhash` is the bundle's CDHash as signed; the record sets the
/// running code's beside it. Returns the record's path when the verdict is
/// a pass.
pub fn prove(
    built: &Built,
    signed_cdhash: &str,
    how: &Open,
    every: Duration,
    env: &[(String, String)],
    args: &[String],
) -> Result<PathBuf, Error> {
    let every = (!every.is_zero()).then_some(every);
    let app = fs::canonicalize(&built.app)
        .map_err(|e| Error::io(format!("resolving {}", built.app.display()), e))?;
    let executable = fs::canonicalize(built.executable())
        .map_err(|e| Error::io(format!("resolving {}", built.executable().display()), e))?;
    let root = app.parent().unwrap_or_else(|| Path::new("."));
    let name = &built.facts.name;
    let record_path = root.join(format!("{name}.launch.txt"));
    let stdout_path = match &how.stdout {
        Some(path) => absolute(path)?,
        None => root.join(format!("{name}.stdout.txt")),
    };
    let stderr_path = match &how.stderr {
        Some(path) => absolute(path)?,
        None => root.join(format!("{name}.stderr.txt")),
    };
    // A run that fails part way must not leave an earlier run's record or
    // output. (Files the command line named are the app's to write.)
    let mut stale = vec![&record_path];
    if how.stdout.is_none() {
        stale.push(&stdout_path);
    }
    if how.stderr.is_none() {
        stale.push(&stderr_path);
    }
    for old in stale {
        match fs::remove_file(old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io(format!("removing {}", old.display()), e));
            }
            _ => {}
        }
    }
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let before = pids_of(&executable)?;
    let caffeinate = Reaped(
        Command::new(CAFFEINATE)
            .arg("-d")
            .arg("-w")
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::io("starting caffeinate -d", e))?,
    );
    let control = caffeinate.0.id();
    let header = Header {
        app: &app,
        signed_cdhash,
        started,
        control,
        every,
        stdout: &stdout_path,
        stderr: &stderr_path,
        env,
        args,
    };
    let command = open_command(
        &app,
        (Some(&stdout_path), Some(&stderr_path)),
        true,
        env,
        args,
    );
    let mut on_progress = |run: &Run| {
        let line = provisional(run, control);
        if let Some(failure) = &run.failure {
            eprintln!(
                "kui-bundle: {failure}; waiting for open to return (record: {})",
                record_path.display()
            );
        } else if let (Some(pid), Some(reading)) = (run.app_pid, run.readings.last())
            && let Verdict::Fail(why) = judge(&parse_assertions(&reading.text), pid, control)
        {
            eprintln!(
                "kui-bundle: reading {} at {} ms FAILED: {why} (the app still runs; record: {})",
                run.readings.len(),
                reading.at.as_millis(),
                record_path.display()
            );
        }
        // The final write below reports an error; a provisional one that
        // fails leaves the previous one.
        let _ = fs::write(&record_path, record_text(&header, run, &line));
    };
    let run = watch(command, &executable, &before, every, &mut on_progress)?;
    drop(caffeinate);

    let verdict = verdict(&run, control);
    let line = match &verdict {
        Verdict::Pass => "PASS".to_owned(),
        Verdict::Fail(why) => format!("FAIL: {why}"),
        Verdict::Inconclusive(why) => format!("INCONCLUSIVE: {why}"),
    };
    fs::write(&record_path, record_text(&header, &run, &line))
        .map_err(|e| Error::io(format!("writing {}", record_path.display()), e))?;
    // The verdict does not judge the running code's hash (ruled): a
    // different or unread one is still named here, not in the record only.
    if let Some(note) = launched_note(&run, signed_cdhash) {
        eprintln!("kui-bundle: {note}");
    }
    match verdict {
        Verdict::Pass => Ok(record_path),
        Verdict::Fail(why) => Err(Error::Launch(format!(
            "launch proof FAILED: {why} (record: {})",
            record_path.display()
        ))),
        Verdict::Inconclusive(why) => Err(Error::Launch(format!(
            "launch proof INCONCLUSIVE: {why} (record: {})",
            record_path.display()
        ))),
    }
}

/// What the run records when the thread that waits for `open` ended
/// without handing over its end (it panicked).
const WAITER_GONE: &str = "the thread that waits for open ended without its exit status";

/// Waits for `open` on a thread of its own and hands its end over the
/// returned channel: the readings sleep on it until the next one is due or
/// `open` returns, so the tool never wakes in between (it polled `open` ten
/// times a second before). The thread owns `open`; if the thread cannot
/// start, dropping it kills and reaps `open`.
fn wait_on_thread(open: Reaped) -> Result<Receiver<OpenEnd>, Error> {
    let (sender, ended) = mpsc::channel();
    thread::Builder::new()
        .name("kui-bundle: open -W".to_owned())
        .spawn(move || {
            let mut open = open;
            let end = match open.0.wait() {
                Ok(status) => {
                    let mut stderr = String::new();
                    if let Some(mut pipe) = open.0.stderr.take() {
                        let _ = pipe.read_to_string(&mut stderr);
                    }
                    OpenEnd {
                        ok: status.success(),
                        status: status.to_string(),
                        stderr,
                    }
                }
                Err(e) => OpenEnd {
                    ok: false,
                    status: format!("unknown: waiting for open failed: {e}"),
                    stderr: String::new(),
                },
            };
            // The receiver outlives the wait: the tool returns only once it
            // has this end.
            let _ = sender.send(end);
        })
        .map_err(|e| Error::io("starting the thread that waits for open", e))?;
    Ok(ended)
}

/// Starts `command` (`open -n -W ...`), finds the app's new pid, reads the
/// assertions at first sight and then every `every` while the app runs,
/// and waits for `open` to return. `on_progress` is called after each
/// reading, and once more when the search or the readings stop early while
/// `open` still waits, so a tool ended then leaves the reason.
///
/// Only starting `open`, or the thread that waits for it, can fail; after
/// that, an error or the search's timeout stops the search or the readings
/// and is kept in the run, so the caller always gets a run to record.
fn watch(
    mut command: Command,
    executable: &Path,
    before: &[u32],
    every: Option<Duration>,
    on_progress: &mut dyn FnMut(&Run),
) -> Result<Run, Error> {
    let open = Reaped(command.spawn().map_err(|e| Error::io("starting open", e))?);
    let start = Instant::now();
    let ended = wait_on_thread(open)?;
    let mut run = Run::default();
    loop {
        match pids_of(executable) {
            Ok(now) => {
                if let Some(pid) = now.into_iter().find(|pid| !before.contains(pid)) {
                    run.app_pid = Some(pid);
                    run.appeared_after = Some(start.elapsed());
                    break;
                }
            }
            Err(e) => {
                run.failure = Some(format!("looking for the app's pid failed: {e}"));
                break;
            }
        }
        match ended.try_recv() {
            Ok(end) => {
                run.open = Some(end);
                break;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                run.failure = Some(WAITER_GONE.to_owned());
                break;
            }
        }
        if start.elapsed() > APPEAR_TIMEOUT {
            run.failure = Some(format!(
                "the app's pid was not seen within {} s of the launch",
                APPEAR_TIMEOUT.as_secs()
            ));
            break;
        }
        thread::sleep(POLL);
    }
    if let (Some(pid), None) = (run.app_pid, &run.failure) {
        loop {
            let at = start.elapsed();
            let reading = pmset_reading().and_then(|text| {
                app_after(pid, executable).map(|app_after| Reading {
                    at,
                    text,
                    app_after,
                })
            });
            let reading = match reading {
                Ok(reading) => reading,
                Err(e) => {
                    run.failure = Some(format!(
                        "reading {} failed, so the readings stopped: {e}",
                        run.readings.len() + 1
                    ));
                    break;
                }
            };
            let alive = reading.app_alive_after();
            run.readings.push(reading);
            if run.launched_cdhash.is_none() {
                // After the first reading, so the first reading is not late
                // by it (two codesign runs, about 25-70 ms); the record
                // names the code it judged.
                run.launched_cdhash = Some(if alive {
                    signature::launched_cdhash(pid).map_err(|e| e.to_string())
                } else {
                    Err("the app no longer ran after reading 1".to_owned())
                });
            }
            on_progress(&run);
            let Some(every) = every.filter(|_| alive) else {
                break;
            };
            // Asleep until the next reading is due or `open` returns.
            // `every` is at most a day (the command line refuses more), so
            // the deadline cannot overflow.
            match ended.recv_timeout(every) {
                Ok(end) => {
                    run.open = Some(end);
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    run.failure = Some(WAITER_GONE.to_owned());
                    break;
                }
            }
        }
    }
    if run.open.is_none() {
        if run.failure.is_some() {
            on_progress(&run);
        }
        run.open = Some(ended.recv().unwrap_or_else(|_| OpenEnd {
            ok: false,
            status: format!("unknown: {WAITER_GONE}"),
            stderr: String::new(),
        }));
    }
    Ok(run)
}

fn yes_no(flag: bool) -> &'static str {
    if flag { "yes" } else { "no" }
}

/// The stderr note for a running code's hash that is not the one signed,
/// or was not read; none when it is the one signed or before the first
/// reading.
fn launched_note(run: &Run, signed_cdhash: &str) -> Option<String> {
    match run.launched_cdhash.as_ref()? {
        Ok(hash) if hash == signed_cdhash => None,
        Ok(hash) => Some(format!(
            "the running code's CDHash is {hash}, NOT the one signed ({signed_cdhash}); the \
             record names it"
        )),
        Err(why) => Some(format!(
            "the running code's CDHash was not read ({why}); the record says so"
        )),
    }
}

/// The record's line naming the running code: its CDHash and whether it is
/// the one signed, or why it was not read; none before the first reading.
fn launched_line(run: &Run, signed_cdhash: &str) -> Option<String> {
    Some(match run.launched_cdhash.as_ref()? {
        Ok(hash) => format!(
            "launched: CDHash {hash} (codesign -d and --verify on the app's pid after reading \
             1), {}",
            if hash == signed_cdhash {
                "the same as signed"
            } else {
                "NOT the one signed"
            }
        ),
        Err(why) => format!("launched: CDHash not read: {why}"),
    })
}

fn record_text(header: &Header<'_>, run: &Run, verdict_line: &str) -> String {
    let control = header.control;
    let mut out = String::new();
    let _ = writeln!(out, "kui-bundle launch record (F-559 proof launch)");
    let _ = writeln!(out, "app: {}", header.app.display());
    let _ = writeln!(out, "signed: CDHash {}", header.signed_cdhash);
    let _ = writeln!(out, "started (unix seconds): {}", header.started);
    let _ = writeln!(
        out,
        "launch: {OPEN} -n -W (LaunchServices; no role pin: no taskpolicy, no priority wrapper; \
         the app's priority, `ps -o pri,nice`, is read after each reading; pri is its highest \
         current thread priority, boosts included, not its role's base)"
    );
    let _ = writeln!(
        out,
        "display kept awake by: {CAFFEINATE} -d -w <the tool's pid>, pid {control}"
    );
    let _ = writeln!(out, "app arguments: {:?}", header.args);
    // Names only: a value may be a secret.
    let names: Vec<&str> = header.env.iter().map(|(name, _)| name.as_str()).collect();
    let _ = writeln!(out, "app environment set: {names:?} (values not recorded)");
    match (run.app_pid, run.appeared_after) {
        (Some(pid), Some(after)) => {
            let _ = writeln!(
                out,
                "app pid: {pid} (seen {} ms after open started)",
                after.as_millis()
            );
        }
        _ => {
            let _ = writeln!(out, "app pid: not seen");
        }
    }
    if let Some(line) = launched_line(run, header.signed_cdhash) {
        let _ = writeln!(out, "{line}");
    }
    match &run.open {
        Some(end) => {
            let _ = writeln!(out, "open exit: {}", end.status);
            if !end.stderr.trim().is_empty() {
                let _ = writeln!(out, "open stderr: {}", end.stderr.trim());
            }
        }
        None => {
            let _ = writeln!(out, "open exit: still waiting for the app");
        }
    }
    let _ = writeln!(out, "app stdout: {}", header.stdout.display());
    let _ = writeln!(out, "app stderr: {}", header.stderr.display());
    let _ = writeln!(
        out,
        "readings: {} ({})",
        run.readings.len(),
        header.every.map_or_else(
            || "the first only".to_owned(),
            |every| format!(
                "at first sight, then every {} ms while the app ran",
                every.as_millis()
            )
        )
    );
    if let Some(failure) = &run.failure {
        let _ = writeln!(out, "stopped early: {failure}");
    }
    let mut whole = Vec::new();
    for (index, reading) in run.readings.iter().enumerate() {
        let assertions = parse_assertions(&reading.text);
        let control_seen = assertions
            .iter()
            .any(|a| a.owner == control && a.kind == CONTROL_KIND);
        let held: Vec<&Assertion> = run.app_pid.map_or_else(Vec::new, |pid| {
            assertions
                .iter()
                .filter(|a| a.owner == pid || a.made_for == Some(pid))
                .collect()
        });
        let _ = writeln!(
            out,
            "  reading {} at {} ms: control ({CONTROL_KIND} owned by caffeinate's pid) {}; \
             assertions owned by or made for the app's pid: {}; app still running after it: {}{}",
            index + 1,
            reading.at.as_millis(),
            if control_seen { "seen" } else { "NOT SEEN" },
            if held.is_empty() {
                "none".to_owned()
            } else {
                held.len().to_string()
            },
            yes_no(reading.app_alive_after()),
            reading.app_after.map_or_else(String::new, |p| format!(
                ", priority {} (nice {})",
                p.pri, p.nice
            ))
        );
        for assertion in &held {
            let _ = writeln!(out, "    {}", assertion.text.replace('\n', "\n    "));
        }
        let failed = !control_seen || !held.is_empty();
        if index == 0 || index + 1 == run.readings.len() || failed {
            whole.push((index, reading));
        }
    }
    let _ = writeln!(out, "verdict: {verdict_line}");
    for (index, reading) in whole {
        let _ = writeln!(
            out,
            "\n{PMSET} -g assertions, reading {} at {} ms:\n",
            index + 1,
            reading.at.as_millis()
        );
        out.push_str(&reading.text);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    #[cfg(target_os = "macos")]
    use kui_frame::counted::{unspoiled, while_running};

    use super::{
        CONTROL_KIND, Header, OpenEnd, PMSET, Priority, Reading, Run, Verdict, judge, open_command,
        parse_assertions, pids_in, priority_in, provisional, record_text, verdict,
    };

    /// The liveness check asks `ps` about one pid and compares its whole
    /// executable path, and reads its priority: this test's own process is
    /// running, with its nice value and a priority in the scheduler's range
    /// (`pri` moves from one read to the next, so it is not compared);
    /// under another path it is not; a pid nothing runs is not.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_liveness_check_asks_about_one_pid_by_its_whole_path() {
        let me = std::fs::canonicalize(std::env::current_exe().expect("this test's path"))
            .expect("canonical");
        let pid = std::process::id();
        let nice = std::process::Command::new("/bin/ps")
            .args(["-o", "nice=", "-p"])
            .arg(pid.to_string())
            .output()
            .expect("ps runs");
        let nice: i32 = String::from_utf8_lossy(&nice.stdout)
            .trim()
            .parse()
            .expect("a number");
        let own = super::app_after(pid, &me)
            .expect("ps runs")
            .expect("this process runs this binary");
        assert_eq!(own.nice, nice);
        assert!((0..=127).contains(&own.pri), "{own:?}");
        assert_eq!(
            super::app_after(pid, Path::new("/bin/sh")).expect("ps runs"),
            None
        );
        assert_eq!(
            super::app_after(i32::MAX as u32, &me).expect("ps runs"),
            None
        );
    }

    /// A `ps -o pri=,nice=,comm=` line: the priority when the whole path
    /// is the executable's (spaces in it, a negative nice); nothing for
    /// another path, a prefix of it, or no line; an error when the path
    /// matches but a number does not read.
    #[test]
    fn reads_the_priority_of_the_apps_own_line() {
        let app = Path::new("/t/debug/bundle/A & <B>.app/Contents/MacOS/a b");
        let line = "  47   0 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b\n";
        assert_eq!(
            priority_in(line, app),
            Ok(Some(Priority { pri: 47, nice: 0 }))
        );
        assert_eq!(
            priority_in("31 -5 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b", app),
            Ok(Some(Priority { pri: 31, nice: -5 }))
        );
        for other in [
            "47 0 /t/debug/bundle/A & <B>.app/Contents/MacOS/a",
            "47 0 /bin/sh",
            "",
            "   \n",
            "47",
        ] {
            assert_eq!(priority_in(other, app), Ok(None), "{other:?}");
        }
        let error = priority_in("x 0 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b", app)
            .expect_err("a priority that does not read");
        assert!(error.contains("do not read"), "{error}");
    }

    /// The shape of a real reading (pids changed): system-wide counts, the
    /// owners' list with detail lines, and kernel assertions after it.
    const READING: &str = "2026-12-07 20:22:54 -0500
Assertion status system-wide:
   PreventUserIdleDisplaySleep    1
   PreventUserIdleSystemSleep     1
Listed by owning process:
   pid 419(WindowServer): [0x000005060009807d] 04:50:01 UserIsActive named: \"tickle\"
   pid 2301(caffeinate): [0x000a440c00058485] 00:04:25 PreventUserIdleDisplaySleep named: \"caffeinate command-line tool\"
\tDetails: caffeinate asserting on behalf of Process ID 2285 for 1200 secs
\tCreated for PID: 2285.
   pid 900(helper): [0x000a440c00098486] 00:00:01 NoIdleSleepAssertion named: \"helper\"
\tCreated for PID: 777.
   pid 362(powerd): [0x00086c890001a6dd] 33:36:12 PreventUserIdleSystemSleep named: \"Powerd\"
Kernel Assertions: 0x100=MAGICWAKE
   id=557  level=255 0x100=MAGICWAKE creat=  mod= description=en0 owner=IOSkywalkNetworkBSDClient
";

    #[test]
    fn reads_owners_kinds_and_who_an_assertion_was_made_for() {
        let found = parse_assertions(READING);
        let summary: Vec<(u32, &str, Option<u32>)> = found
            .iter()
            .map(|a| (a.owner, a.kind.as_str(), a.made_for))
            .collect();
        assert_eq!(
            summary,
            [
                (419, "UserIsActive", None),
                (2301, CONTROL_KIND, Some(2285)),
                (900, "NoIdleSleepAssertion", Some(777)),
                (362, "PreventUserIdleSystemSleep", None),
            ]
        );
    }

    #[test]
    fn passes_only_with_the_control_seen_and_nothing_held_by_the_app() {
        let found = parse_assertions(READING);
        assert_eq!(judge(&found, 1234, 2301), Verdict::Pass);
        // Owned by the app.
        assert!(
            matches!(judge(&found, 419, 2301), Verdict::Fail(why) if why.contains("UserIsActive"))
        );
        // Made for the app by another process.
        assert!(
            matches!(judge(&found, 777, 2301), Verdict::Fail(why) if why.contains("NoIdleSleepAssertion"))
        );
        // The control: caffeinate not seen holding its assertion.
        assert!(matches!(judge(&found, 1234, 5555), Verdict::Fail(why) if why.contains("control")));
        // A reading that parsed to nothing fails on the control.
        assert!(matches!(
            judge(&parse_assertions(""), 1234, 2301),
            Verdict::Fail(_)
        ));
    }
    #[test]
    fn finds_the_apps_pids_by_their_whole_executable_path() {
        let app = Path::new("/t/debug/bundle/A & <B>.app/Contents/MacOS/a b");
        let listing = "    1 /sbin/launchd
  412 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b
  413 /t/debug/bundle/A & <B>.app/Contents/MacOS/a
  414 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b c
  x15 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b
99999 /t/debug/bundle/A & <B>.app/Contents/MacOS/a b
";
        // A path with spaces matches whole; a prefix, a longer path and a
        // line whose pid is not a number do not.
        assert_eq!(pids_in(listing, app), [412, 99999]);
        assert!(pids_in("", app).is_empty());
    }

    fn reading(at_ms: u64, text: &str, app_alive_after: bool) -> Reading {
        Reading {
            at: Duration::from_millis(at_ms),
            text: text.to_owned(),
            app_after: app_alive_after.then_some(Priority { pri: 47, nice: 0 }),
        }
    }

    fn run(app_pid: Option<u32>, readings: Vec<Reading>, open_ok: bool) -> Run {
        Run {
            app_pid,
            appeared_after: app_pid.map(|_| Duration::from_millis(80)),
            readings,
            launched_cdhash: None,
            failure: None,
            open: Some(OpenEnd {
                ok: open_ok,
                status: if open_ok {
                    "exit status: 0"
                } else {
                    "exit status: 1"
                }
                .to_owned(),
                stderr: if open_ok {
                    ""
                } else {
                    "LSOpenURLsWithRole() failed"
                }
                .to_owned(),
            }),
        }
    }

    /// Every reading is judged; a pass needs one taken with the app still
    /// running; a missing pid or a failed `open` is inconclusive, never a
    /// pass.
    #[test]
    fn the_run_passes_only_when_every_reading_is_clean_and_one_saw_the_app_alive() {
        let clean = |at, alive| reading(at, READING, alive);
        // An assertion made for the app (pid 777) from the first reading:
        // the failure names that reading.
        let held_from_first = run(Some(777), vec![clean(90, true), clean(5090, true)], true);
        assert!(
            matches!(verdict(&held_from_first, 2301), Verdict::Fail(ref why) if why.contains("reading at 90 ms"))
        );
        let pass = run(Some(1234), vec![clean(90, true), clean(5090, false)], true);
        assert_eq!(verdict(&pass, 2301), Verdict::Pass);
        // An assertion the app takes after the first reading fails the run
        // at the reading that sees it.
        let assertion_later = READING.replace(
            "Kernel Assertions:",
            "   pid 1234(app): [0x1] 00:00:01 PreventUserIdleSystemSleep named: \"x\"\nKernel Assertions:",
        );
        let later = run(
            Some(1234),
            vec![clean(90, true), reading(5090, &assertion_later, true)],
            true,
        );
        assert!(
            matches!(verdict(&later, 2301), Verdict::Fail(ref why) if why.contains("reading at 5090 ms")),
            "{:?}",
            verdict(&later, 2301)
        );
        let exited = run(Some(1234), vec![clean(90, false)], true);
        assert!(
            matches!(verdict(&exited, 2301), Verdict::Inconclusive(ref why) if why.contains("had exited"))
        );
        let returned = run(None, Vec::new(), true);
        assert!(
            matches!(verdict(&returned, 2301), Verdict::Inconclusive(ref why) if why.contains("open returned before the app's pid was seen"))
        );
        let mut timed_out = run(None, Vec::new(), true);
        timed_out.failure = Some("the app's pid was not seen within 20 s of the launch".to_owned());
        assert!(
            matches!(verdict(&timed_out, 2301), Verdict::Inconclusive(ref why) if why.contains("not seen within 20 s"))
        );
        let open_failed = run(None, Vec::new(), false);
        assert!(
            matches!(verdict(&open_failed, 2301), Verdict::Inconclusive(ref why) if why.contains("open failed (exit status: 1): LSOpenURLsWithRole"))
        );
        // `open` ended with an error while the app ran (killed, say): the
        // readings stopped part way, so clean ones do not pass.
        let open_died = run(Some(1234), vec![clean(90, true)], false);
        assert!(
            matches!(verdict(&open_died, 2301), Verdict::Inconclusive(ref why) if why.contains("open ended with an error"))
        );
    }

    /// A reading that could not be taken stops the readings: the run is
    /// inconclusive with the reason, never a pass, unless an earlier reading
    /// already failed, which stays a failure.
    #[test]
    fn a_reading_that_could_not_be_taken_is_inconclusive() {
        let clean = |at, alive| reading(at, READING, alive);
        let mut stopped = run(Some(1234), vec![clean(90, true)], true);
        stopped.failure =
            Some("reading 2 failed, so the readings stopped: running pmset".to_owned());
        assert!(
            matches!(verdict(&stopped, 2301), Verdict::Inconclusive(ref why) if why.contains("reading 2 failed"))
        );
        let mut failed_first = run(Some(777), vec![clean(90, true)], true);
        failed_first.failure = stopped.failure.clone();
        assert!(matches!(verdict(&failed_first, 2301), Verdict::Fail(_)));
        // No pid: the search's own failure is the reason.
        let mut no_pid = run(None, Vec::new(), true);
        no_pid.failure = Some("looking for the app's pid failed: running ps".to_owned());
        assert!(
            matches!(verdict(&no_pid, 2301), Verdict::Inconclusive(ref why) if why.contains("looking for the app's pid"))
        );
    }

    /// The record written while the app runs says so, and shows a failing
    /// reading at once.
    #[test]
    fn the_provisional_verdict_says_running_or_names_the_failure() {
        let clean = |at, alive| reading(at, READING, alive);
        let mut running = run(Some(1234), vec![clean(90, true), clean(5090, true)], true);
        running.open = None;
        assert!(provisional(&running, 2301).starts_with("RUNNING: 2 reading(s), none failing"));
        let mut failing = run(Some(777), vec![clean(90, true)], true);
        failing.open = None;
        let line = provisional(&failing, 2301);
        assert!(
            line.starts_with("FAIL: ") && line.contains("reading at 90 ms"),
            "{line}"
        );
        // The readings stopped, or the pid was never seen, while `open`
        // still waits: the record says why at once.
        let mut stopped = run(Some(1234), vec![clean(90, true)], true);
        stopped.open = None;
        stopped.failure =
            Some("reading 2 failed, so the readings stopped: running pmset".to_owned());
        let line = provisional(&stopped, 2301);
        assert!(
            line.starts_with("INCONCLUSIVE so far: reading 2 failed"),
            "{line}"
        );
        let mut unseen = run(None, Vec::new(), true);
        unseen.open = None;
        unseen.failure = Some("the app's pid was not seen within 20 s of the launch".to_owned());
        let line = provisional(&unseen, 2301);
        assert!(
            line.starts_with("INCONCLUSIVE so far: the app's pid was not seen"),
            "{line}"
        );
        // An earlier failing reading stays the headline.
        failing.failure = stopped.failure.clone();
        assert!(provisional(&failing, 2301).starts_with("FAIL: "));
    }

    /// `open`'s arguments: a new instance, `-W` when waited for, the output
    /// files, each variable, the app, then `--args` only when there are
    /// arguments.
    #[test]
    fn the_open_command_carries_each_option_in_order() {
        let strings = |command: &std::process::Command| -> Vec<String> {
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let full = open_command(
            Path::new("/b/A b.app"),
            (Some(Path::new("/o/out.txt")), Some(Path::new("/o/err.txt"))),
            true,
            &[
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), "x=y".to_owned()),
            ],
            &["one".to_owned(), "--two".to_owned()],
        );
        assert_eq!(full.get_program(), "/usr/bin/open");
        assert_eq!(
            strings(&full),
            [
                "-n",
                "-W",
                "--stdout",
                "/o/out.txt",
                "--stderr",
                "/o/err.txt",
                "--env",
                "A=1",
                "--env",
                "B=x=y",
                "/b/A b.app",
                "--args",
                "one",
                "--two",
            ]
        );
        let bare = open_command(Path::new("/b/A.app"), (None, None), false, &[], &[]);
        assert_eq!(strings(&bare), ["-n", "/b/A.app"]);
    }

    /// The record names the variables set but never their values, says
    /// `open` still waits, and keeps whole the first, the failing and the
    /// last readings (a clean one between them is a line only).
    #[test]
    fn the_record_keeps_names_not_values_and_the_readings_that_matter() {
        let assertion_later = READING.replace(
            "Kernel Assertions:",
            "   pid 1234(app): [0x1] 00:00:01 PreventUserIdleSystemSleep named: \"x\"\nKernel Assertions:",
        );
        let mut running = run(
            Some(1234),
            vec![
                reading(90, READING, true),
                reading(5090, &assertion_later, true),
                reading(10090, READING, true),
                reading(15090, READING, true),
            ],
            true,
        );
        running.open = None;
        let env = [("PROBE_TOKEN".to_owned(), "hidden-value".to_owned())];
        let args = ["a b".to_owned()];
        let signed = "5349f15f7202503288577c1c530d17c83d969362";
        running.launched_cdhash = Some(Ok(signed.to_owned()));
        let header = Header {
            app: Path::new("/b/A.app"),
            signed_cdhash: signed,
            started: 1,
            control: 2301,
            every: Some(Duration::from_secs(5)),
            stdout: Path::new("/b/A.stdout.txt"),
            stderr: Path::new("/b/A.stderr.txt"),
            env: &env,
            args: &args,
        };
        let text = record_text(&header, &running, &provisional(&running, 2301));
        assert!(text.contains("app environment set: [\"PROBE_TOKEN\"] (values not recorded)"));
        assert!(!text.contains("hidden-value"));
        assert!(text.contains("app arguments: [\"a b\"]"));
        assert!(text.contains("open exit: still waiting for the app"));
        assert!(text.contains("verdict: FAIL: ") && text.contains("reading at 5090 ms"));
        assert!(text.contains("the app's priority, `ps -o pri,nice`, is read after each reading"));
        assert!(text.contains(&format!("signed: CDHash {signed}\n")));
        assert!(text.contains(&format!(
            "launched: CDHash {signed} (codesign -d and --verify on the app's pid after reading \
             1), the same as signed\n"
        )));
        // Another hash is named as not the one signed; one not read says
        // why; before the first reading there is no line.
        running.launched_cdhash = Some(Ok("1b0ea3e27fb70399a5f15776aec9e556651f751c".to_owned()));
        let text_other = record_text(&header, &running, "x");
        assert!(text_other.contains(
            "launched: CDHash 1b0ea3e27fb70399a5f15776aec9e556651f751c (codesign -d and --verify \
             on the app's pid after reading 1), NOT the one signed"
        ));
        // Stderr names a hash that is not the one signed, or not read,
        // too; nothing when it is the one signed or before reading 1.
        assert_eq!(
            super::launched_note(&running, signed).as_deref(),
            Some(
                "the running code's CDHash is 1b0ea3e27fb70399a5f15776aec9e556651f751c, NOT the \
                 one signed (5349f15f7202503288577c1c530d17c83d969362); the record names it"
            )
        );
        running.launched_cdhash = Some(Err("codesign -d 1234 failed: gone".to_owned()));
        let text_unread = record_text(&header, &running, "x");
        assert!(text_unread.contains("launched: CDHash not read: codesign -d 1234 failed: gone\n"));
        assert_eq!(
            super::launched_note(&running, signed).as_deref(),
            Some(
                "the running code's CDHash was not read (codesign -d 1234 failed: gone); the \
                 record says so"
            )
        );
        running.launched_cdhash = Some(Ok(signed.to_owned()));
        assert_eq!(super::launched_note(&running, signed), None);
        running.launched_cdhash = None;
        assert!(!record_text(&header, &running, "x").contains("launched:"));
        assert_eq!(super::launched_note(&running, signed), None);
        for (number, at, whole) in [
            (1, 90, true),
            (2, 5090, true),
            (3, 10090, false),
            (4, 15090, true),
        ] {
            let line = text
                .lines()
                .find(|l| l.starts_with(&format!("  reading {number} at {at} ms: ")))
                .expect("a line per reading");
            assert!(
                line.ends_with("app still running after it: yes, priority 47 (nice 0)"),
                "{line}"
            );
            assert_eq!(
                text.contains(&format!(
                    "{PMSET} -g assertions, reading {number} at {at} ms:"
                )),
                whole,
                "reading {number}"
            );
        }
    }

    /// How long a watch around a 3 s stand-in may take, counted
    /// ([`kui_frame::counted::while_running`]): a stop of the test run (a
    /// timing check pauses it for minutes) counts at most one poll gap, and
    /// a try whose wall time reached this while its counted time did not
    /// is made again ([`kui_frame::counted::unspoiled`]), so a wait that
    /// ran its whole length cannot hide in a stop.
    #[cfg(target_os = "macos")]
    const WAIT_ENDS_WITHIN: Duration = Duration::from_secs(10);

    /// `open` returning while the readings wait for the next one ends the
    /// wait at once, not at the next reading: a stand-in `open` that is
    /// itself the "app" (a copy of this test binary in a folder of its
    /// own, sleeping 3 s: no other process runs from its path) is seen,
    /// read once, and its exit ends a 30 s
    /// wait about three seconds later. (Three, not one: the first
    /// reading's `ps` and `pmset` runs and the two codesign runs on the
    /// pid must end while it still runs.) The wait is judged by counted
    /// time ([`WAIT_ENDS_WITHIN`]).
    #[cfg(target_os = "macos")]
    #[test]
    fn open_returning_ends_the_wait_between_readings() {
        let stand_in = StandIn::new("open-returning");
        let me = &stand_in.exe;
        let (run, calls) = unspoiled(|| {
            let before = super::pids_of(me).expect("ps runs");
            let command = crate::test_process::sleeper(me, 3000);
            let mut calls = 0;
            let (run, took) = while_running(|| {
                super::watch(
                    command,
                    me,
                    &before,
                    Some(Duration::from_secs(30)),
                    &mut |_: &Run| calls += 1,
                )
                .expect("starts")
            });
            if took.spoiled(WAIT_ENDS_WITHIN) {
                return None;
            }
            assert!(took.counted < WAIT_ENDS_WITHIN, "the wait took {took:?}");
            Some((run, calls))
        });
        assert!(run.app_pid.is_some() && run.failure.is_none(), "{run:?}");
        assert_eq!(run.readings.len(), 1, "{run:?}");
        assert_eq!(calls, 1);
        assert!(run.open.as_ref().is_some_and(|end| end.ok), "{run:?}");
        // The running code's CDHash, read after the first reading.
        let hash = run.launched_cdhash.expect("read after reading 1");
        assert_eq!(
            hash,
            super::signature::cdhash_of_path(me).map_err(|e| e.to_string())
        );
    }

    /// A copy of this test binary in a folder of its own, removed when
    /// dropped: a stand-in app no other test's process runs from (two
    /// tests that ran this binary itself could each adopt the other's).
    struct StandIn {
        dir: std::path::PathBuf,
        exe: std::path::PathBuf,
    }

    impl StandIn {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kui-bundle-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("a folder");
            let exe = dir.join("stand-in");
            std::fs::copy(std::env::current_exe().expect("this test's path"), &exe)
                .expect("a copy");
            let exe = std::fs::canonicalize(exe).expect("canonical");
            Self { dir, exe }
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The wait between readings ends when the next one is due: a stand-in
    /// (a copy of this test binary in a folder of its own) that lives 3 s,
    /// read every 250 ms, is read more than once (at least twice, as the
    /// first reading's codesign runs take some of the time), and the run
    /// still ends with its `open`, within [`WAIT_ENDS_WITHIN`] counted.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_due_reading_ends_the_wait() {
        let stand_in = StandIn::new("due-reading");
        let me = &stand_in.exe;
        let (run, calls) = unspoiled(|| {
            let before = super::pids_of(me).expect("ps runs");
            let command = crate::test_process::sleeper(me, 3000);
            let mut calls = 0;
            let (run, took) = while_running(|| {
                super::watch(
                    command,
                    me,
                    &before,
                    Some(Duration::from_millis(250)),
                    &mut |_: &Run| calls += 1,
                )
                .expect("starts")
            });
            if took.spoiled(WAIT_ENDS_WITHIN) {
                return None;
            }
            assert!(took.counted < WAIT_ENDS_WITHIN, "the wait took {took:?}");
            Some((run, calls))
        });
        assert!(run.app_pid.is_some() && run.failure.is_none(), "{run:?}");
        assert!(run.readings.len() >= 2, "{run:?}");
        assert_eq!(calls, run.readings.len());
        assert!(run.open.as_ref().is_some_and(|end| end.ok), "{run:?}");
    }

    /// A launch whose `open` returns at once, cleanly or with an error,
    /// comes back as a run (no early return), sees no pid, calls back
    /// nothing, and is never a pass.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_open_that_returns_at_once_is_recorded_and_inconclusive() {
        let nothing = Path::new("/nonexistent/kui-bundle-test/A.app/Contents/MacOS/a");
        for (program, expected) in [
            (
                "/usr/bin/true",
                "open returned before the app's pid was seen",
            ),
            ("/usr/bin/false", "open failed (exit status: 1)"),
        ] {
            let mut calls = 0;
            let run = super::watch(
                std::process::Command::new(program),
                nothing,
                &[],
                Some(Duration::from_secs(1)),
                &mut |_: &Run| calls += 1,
            )
            .expect("starts");
            assert!(run.app_pid.is_none() && run.failure.is_none(), "{run:?}");
            assert!(run.open.is_some());
            assert_eq!(calls, 0);
            assert!(
                matches!(verdict(&run, 2301), Verdict::Inconclusive(ref why) if why.contains(expected)),
                "{program}: {:?}",
                verdict(&run, 2301)
            );
        }
    }
}
