//! The proof launch (F-559): the bundle runs as a user's app would, and a
//! record shows that the app itself holds no power assertion.
//!
//! - `open -n -W`: a new instance through LaunchServices, waited for. No
//!   role pin (no `taskpolicy`, no `at-owner-priority` wrapper): the app runs
//!   at the role LaunchServices gives it.
//! - A separate `caffeinate -d` keeps the display awake for the run, so the
//!   app never needs to.
//! - `pmset -g assertions`, read while the app runs, is kept whole in the
//!   record with a verdict: no assertion owned by, or made for, the app's
//!   pid. Its control: the same reading must show caffeinate's own
//!   `PreventUserIdleDisplaySleep`, so a reading or a parse that saw nothing
//!   fails instead of passing.

use std::fmt::Write as _;
use std::fs;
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

/// Stops `caffeinate` however the launch ends.
struct Caffeinate(Child);

impl Drop for Caffeinate {
    fn drop(&mut self) {
        // It may have ended already; either way it is reaped.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
            (Path::new(command.trim()) == executable)
                .then(|| pid.parse().ok())
                .flatten()
        })
        .collect())
}

fn pmset_reading() -> Result<String, Error> {
    let output = Command::new(PMSET)
        .args(["-g", "assertions"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io("running pmset", e))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// What the run saw.
struct Run {
    app_pid: Option<u32>,
    appeared_after: Option<Duration>,
    alive_after_reading: bool,
    reading: Option<String>,
    open_status: String,
    open_stderr: String,
}

/// Launches `built` as F-559's proof run and writes the record beside the
/// bundle. Returns the record's path when the verdict is a pass.
pub fn launch(built: &Built, args: &[String]) -> Result<PathBuf, Error> {
    let app = fs::canonicalize(&built.app)
        .map_err(|e| Error::io(format!("resolving {}", built.app.display()), e))?;
    let root = app.parent().unwrap_or_else(|| Path::new("."));
    let name = &built.facts.name;
    let record_path = root.join(format!("{name}.launch.txt"));
    let stdout_path = root.join(format!("{name}.stdout.txt"));
    let stderr_path = root.join(format!("{name}.stderr.txt"));
    let executable = app
        .join("Contents")
        .join("MacOS")
        .join(&built.facts.executable);
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let before = pids_of(&executable)?;
    let caffeinate = Caffeinate(
        Command::new(CAFFEINATE)
            .arg("-d")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::io("starting caffeinate -d", e))?,
    );
    let control = caffeinate.0.id();
    let run = run_app(&app, &executable, &before, args, &stdout_path, &stderr_path)?;
    drop(caffeinate);

    let verdict = match (&run.reading, run.app_pid) {
        (Some(reading), Some(pid)) if run.alive_after_reading => {
            judge(&parse_assertions(reading), pid, control)
        }
        (Some(_), Some(pid)) => Verdict::Inconclusive(format!(
            "the app (pid {pid}) had exited by the end of the reading"
        )),
        _ => Verdict::Inconclusive(format!(
            "the app's pid was not seen within {} s of the launch (it may have exited first)",
            APPEAR_TIMEOUT.as_secs()
        )),
    };
    let record = record_text(
        &app,
        started,
        control,
        &run,
        &verdict,
        &stdout_path,
        &stderr_path,
    );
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
    stdout: &Path,
    stderr: &Path,
) -> Result<Run, Error> {
    let mut open = Command::new(OPEN);
    open.args(["-n", "-W", "--stdout"])
        .arg(stdout)
        .arg("--stderr")
        .arg(stderr)
        .arg(app);
    if !args.is_empty() {
        open.arg("--args").args(args);
    }
    let mut child = open
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::io("starting open", e))?;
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
        let gone = child
            .try_wait()
            .map_err(|e| Error::io("waiting for open", e))?
            .is_some();
        if gone || start.elapsed() > APPEAR_TIMEOUT {
            break;
        }
        thread::sleep(POLL);
    }
    let reading = match app_pid {
        Some(_) => Some(pmset_reading()?),
        None => None,
    };
    let alive_after_reading = match app_pid {
        Some(pid) => pids_of(executable)?.contains(&pid),
        None => false,
    };
    let output = child
        .wait_with_output()
        .map_err(|e| Error::io("waiting for open", e))?;
    Ok(Run {
        app_pid,
        appeared_after,
        alive_after_reading,
        reading,
        open_status: output.status.to_string(),
        open_stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn record_text(
    app: &Path,
    started: u64,
    control: u32,
    run: &Run,
    verdict: &Verdict,
    stdout: &Path,
    stderr: &Path,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "kui-bundle launch record (F-559 proof launch)");
    let _ = writeln!(out, "app: {}", app.display());
    let _ = writeln!(out, "started (unix seconds): {started}");
    let _ = writeln!(
        out,
        "launch: {OPEN} -n -W (LaunchServices; no role pin: no taskpolicy, no at-owner-priority)"
    );
    let _ = writeln!(out, "display kept awake by: {CAFFEINATE} -d, pid {control}");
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
    let _ = writeln!(
        out,
        "app still running after the reading: {}",
        if run.alive_after_reading { "yes" } else { "no" }
    );
    let _ = writeln!(out, "open exit: {}", run.open_status);
    if !run.open_stderr.trim().is_empty() {
        let _ = writeln!(out, "open stderr: {}", run.open_stderr.trim());
    }
    let _ = writeln!(out, "app stdout: {}", stdout.display());
    let _ = writeln!(out, "app stderr: {}", stderr.display());
    if let (Some(reading), Some(pid)) = (&run.reading, run.app_pid) {
        let assertions = parse_assertions(reading);
        let control_lines: Vec<&Assertion> =
            assertions.iter().filter(|a| a.owner == control).collect();
        let app_lines: Vec<&Assertion> = assertions
            .iter()
            .filter(|a| a.owner == pid || a.made_for == Some(pid))
            .collect();
        let _ = writeln!(
            out,
            "control ({CONTROL_KIND} owned by caffeinate's pid): {}",
            if control_lines.iter().any(|a| a.kind == CONTROL_KIND) {
                "seen"
            } else {
                "NOT SEEN"
            }
        );
        let _ = writeln!(
            out,
            "assertions owned by or made for the app's pid: {}",
            if app_lines.is_empty() {
                "none".to_owned()
            } else {
                app_lines.len().to_string()
            }
        );
        for assertion in app_lines {
            let _ = writeln!(out, "  {}", assertion.text.replace('\n', "\n  "));
        }
    }
    let verdict_line = match verdict {
        Verdict::Pass => "PASS".to_owned(),
        Verdict::Fail(why) => format!("FAIL: {why}"),
        Verdict::Inconclusive(why) => format!("INCONCLUSIVE: {why}"),
    };
    let _ = writeln!(out, "verdict: {verdict_line}");
    if let Some(reading) = &run.reading {
        let _ = writeln!(out, "\n{PMSET} -g assertions, read while the app ran:\n");
        out.push_str(reading);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{CONTROL_KIND, Verdict, judge, parse_assertions};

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
}
