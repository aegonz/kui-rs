//! The proof launch (F-559): the bundle runs as a user's app would, and a
//! record shows that the app itself holds no power assertion.
//!
//! - `open -n -W`: a new instance through LaunchServices, waited for. No
//!   role pin (no `taskpolicy`, no `at-owner-priority` wrapper): the app runs
//!   at the role LaunchServices gives it.
//! - A separate `caffeinate -d` keeps the display awake for the run, so the
//!   app never needs to. It watches the tool's own pid (`-w`), so it ends
//!   with the tool even when a signal kills the tool.
//! - `pmset -g assertions` is read when the app's pid first appears and
//!   then every few seconds while it runs (`--launch-every`). Every reading
//!   is judged: no assertion owned by, or made for, the app's pid. Its
//!   control: each reading must show caffeinate's own
//!   `PreventUserIdleDisplaySleep`, so a reading or a parse that saw nothing
//!   fails instead of passing. The record keeps a line per reading and the
//!   first, the last and any failing reading whole.

use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::Error;
use crate::bundle::Built;

const OPEN: &str = "/usr/bin/open";
const CAFFEINATE: &str = "/usr/bin/caffeinate";
const PMSET: &str = "/usr/bin/pmset";
const PS: &str = "/bin/ps";

/// How long the app may take to appear after `open` starts.
const APPEAR_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the process list is read while waiting for the app.
const POLL: Duration = Duration::from_millis(25);
/// How often the tool looks whether `open` has returned between readings.
const WAIT_POLL: Duration = Duration::from_millis(100);
/// The default time between two readings (`--launch-every`).
pub const DEFAULT_EVERY: Duration = Duration::from_secs(5);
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

/// The pids of the processes running `executable`, read from `ps`.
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
    /// When it was taken, from the start of `open`.
    at: Duration,
    text: String,
    /// Whether the app's pid was still running once the reading was taken.
    app_alive_after: bool,
}

/// What the run saw.
#[derive(Debug)]
struct Run {
    app_pid: Option<u32>,
    appeared_after: Option<Duration>,
    readings: Vec<Reading>,
    open_ok: bool,
    open_status: String,
    open_stderr: String,
}

/// The run's verdict. Every reading is judged, so an assertion the app takes
/// at any time it is read fails the run; at least one reading must have been
/// taken with the app still running after it.
fn verdict(run: &Run, control: u32) -> Verdict {
    let Some(pid) = run.app_pid else {
        return Verdict::Inconclusive(if run.open_ok {
            format!(
                "the app's pid was not seen within {} s of the launch (it may have exited first)",
                APPEAR_TIMEOUT.as_secs()
            )
        } else {
            format!(
                "open failed ({}): {}",
                run.open_status,
                run.open_stderr.trim()
            )
        });
    };
    for reading in &run.readings {
        if let Verdict::Fail(why) = judge(&parse_assertions(&reading.text), pid, control) {
            return Verdict::Fail(format!("{why} (reading at {} ms)", reading.at.as_millis()));
        }
    }
    if run.readings.iter().any(|r| r.app_alive_after) {
        Verdict::Pass
    } else {
        Verdict::Inconclusive(format!(
            "the app (pid {pid}) had exited by the end of the first reading"
        ))
    }
}

/// Launches `built` as F-559's proof run and writes the record beside it.
///
/// `every` is the time between readings; `None` takes the first reading
/// only. Returns the record's path when the verdict is a pass.
pub fn launch(built: &Built, args: &[String], every: Option<Duration>) -> Result<PathBuf, Error> {
    let app = fs::canonicalize(&built.app)
        .map_err(|e| Error::io(format!("resolving {}", built.app.display()), e))?;
    let executable = fs::canonicalize(built.executable())
        .map_err(|e| Error::io(format!("resolving {}", built.executable().display()), e))?;
    let root = app.parent().unwrap_or_else(|| Path::new("."));
    let name = &built.facts.name;
    let record_path = root.join(format!("{name}.launch.txt"));
    let stdout_path = root.join(format!("{name}.stdout.txt"));
    let stderr_path = root.join(format!("{name}.stderr.txt"));
    // A run that fails part way must not leave an earlier run's record.
    for old in [&record_path, &stdout_path, &stderr_path] {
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
    let paths = (stdout_path.as_path(), stderr_path.as_path());
    let run = run_app(&app, &executable, &before, args, paths, every)?;
    drop(caffeinate);

    let verdict = verdict(&run, control);
    let record = record_text(&app, started, control, every, &run, &verdict, paths);
    fs::write(&record_path, record)
        .map_err(|e| Error::io(format!("writing {}", record_path.display()), e))?;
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

fn run_app(
    app: &Path,
    executable: &Path,
    before: &[u32],
    args: &[String],
    (stdout, stderr): (&Path, &Path),
    every: Option<Duration>,
) -> Result<Run, Error> {
    let mut command = Command::new(OPEN);
    command
        .args(["-n", "-W", "--stdout"])
        .arg(stdout)
        .arg("--stderr")
        .arg(stderr)
        .arg(app);
    if !args.is_empty() {
        command.arg("--args").args(args);
    }
    let mut open = Reaped(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::io("starting open", e))?,
    );
    let start = Instant::now();
    let mut app_pid = None;
    let mut appeared_after = None;
    loop {
        let now = pids_of(executable)?;
        if let Some(pid) = now.into_iter().find(|pid| !before.contains(pid)) {
            app_pid = Some(pid);
            appeared_after = Some(start.elapsed());
            break;
        }
        let gone = open
            .0
            .try_wait()
            .map_err(|e| Error::io("waiting for open", e))?
            .is_some();
        if gone || start.elapsed() > APPEAR_TIMEOUT {
            break;
        }
        thread::sleep(POLL);
    }
    let mut readings = Vec::new();
    if let Some(pid) = app_pid {
        'readings: loop {
            let text = pmset_reading()?;
            let app_alive_after = pids_of(executable)?.contains(&pid);
            readings.push(Reading {
                at: start.elapsed(),
                text,
                app_alive_after,
            });
            let Some(every) = every.filter(|_| app_alive_after) else {
                break;
            };
            let next = Instant::now() + every;
            while Instant::now() < next {
                let returned = open
                    .0
                    .try_wait()
                    .map_err(|e| Error::io("waiting for open", e))?
                    .is_some();
                if returned {
                    break 'readings;
                }
                thread::sleep(WAIT_POLL);
            }
        }
    }
    let status = open
        .0
        .wait()
        .map_err(|e| Error::io("waiting for open", e))?;
    let mut open_stderr = String::new();
    if let Some(mut pipe) = open.0.stderr.take() {
        let _ = pipe.read_to_string(&mut open_stderr);
    }
    Ok(Run {
        app_pid,
        appeared_after,
        readings,
        open_ok: status.success(),
        open_status: status.to_string(),
        open_stderr,
    })
}

fn yes_no(flag: bool) -> &'static str {
    if flag { "yes" } else { "no" }
}

fn record_text(
    app: &Path,
    started: u64,
    control: u32,
    every: Option<Duration>,
    run: &Run,
    verdict: &Verdict,
    (stdout, stderr): (&Path, &Path),
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "kui-bundle launch record (F-559 proof launch)");
    let _ = writeln!(out, "app: {}", app.display());
    let _ = writeln!(out, "started (unix seconds): {started}");
    let _ = writeln!(
        out,
        "launch: {OPEN} -n -W (LaunchServices; no role pin: no taskpolicy, no at-owner-priority)"
    );
    let _ = writeln!(
        out,
        "display kept awake by: {CAFFEINATE} -d -w <the tool's pid>, pid {control}"
    );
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
    let _ = writeln!(out, "open exit: {}", run.open_status);
    if !run.open_stderr.trim().is_empty() {
        let _ = writeln!(out, "open stderr: {}", run.open_stderr.trim());
    }
    let _ = writeln!(out, "app stdout: {}", stdout.display());
    let _ = writeln!(out, "app stderr: {}", stderr.display());
    let _ = writeln!(
        out,
        "readings: {} ({})",
        run.readings.len(),
        every.map_or_else(
            || "the first only".to_owned(),
            |every| format!(
                "at first sight, then every {} ms while the app ran",
                every.as_millis()
            )
        )
    );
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
             assertions owned by or made for the app's pid: {}; app still running after it: {}",
            index + 1,
            reading.at.as_millis(),
            if control_seen { "seen" } else { "NOT SEEN" },
            if held.is_empty() {
                "none".to_owned()
            } else {
                held.len().to_string()
            },
            yes_no(reading.app_alive_after)
        );
        for assertion in &held {
            let _ = writeln!(out, "    {}", assertion.text.replace('\n', "\n    "));
        }
        let failed = !control_seen || !held.is_empty();
        if index == 0 || index + 1 == run.readings.len() || failed {
            whole.push((index, reading));
        }
    }
    let verdict_line = match verdict {
        Verdict::Pass => "PASS".to_owned(),
        Verdict::Fail(why) => format!("FAIL: {why}"),
        Verdict::Inconclusive(why) => format!("INCONCLUSIVE: {why}"),
    };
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

    use super::{CONTROL_KIND, Reading, Run, Verdict, judge, parse_assertions, pids_in, verdict};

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
            app_alive_after,
        }
    }

    fn run(app_pid: Option<u32>, readings: Vec<Reading>, open_ok: bool) -> Run {
        Run {
            app_pid,
            appeared_after: app_pid.map(|_| Duration::from_millis(80)),
            readings,
            open_ok,
            open_status: if open_ok {
                "exit status: 0"
            } else {
                "exit status: 1"
            }
            .to_owned(),
            open_stderr: if open_ok {
                ""
            } else {
                "LSOpenURLsWithRole() failed"
            }
            .to_owned(),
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
        let late = run(Some(777), vec![clean(90, true), clean(5090, true)], true);
        assert!(
            matches!(verdict(&late, 2301), Verdict::Fail(ref why) if why.contains("reading at 90 ms"))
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
        let unseen = run(None, Vec::new(), true);
        assert!(
            matches!(verdict(&unseen, 2301), Verdict::Inconclusive(ref why) if why.contains("not seen"))
        );
        let open_failed = run(None, Vec::new(), false);
        assert!(
            matches!(verdict(&open_failed, 2301), Verdict::Inconclusive(ref why) if why.contains("open failed (exit status: 1): LSOpenURLsWithRole"))
        );
    }
}
