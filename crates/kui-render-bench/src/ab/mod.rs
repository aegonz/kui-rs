//! The paired before-and-after check of CPU work per frame (`kui-render-bench
//! ab`), and the driver kui-ab shares.
//!
//! `run` measures a tool's workloads in this process and prints one JSON
//! array: per workload, the instructions retired and cycles of the process
//! and of the frame thread, allocations, bytes allocated, wall time and
//! published frames, over its measured frames. `compare` runs two builds of
//! `run` (base and head) as child processes, interleaved round by round,
//! and judges head against base ([`compare`]); a failure is run a second
//! time and stands only when the same workload fails again.
//! `scripts/v2-ab-check.sh` builds the two commits and calls `compare` once
//! per tool; docs/perf/v2-ab-check.md says what the numbers mean.
//!
//! Two tools use this driver: `kui-render-bench ab`, whose workloads are the
//! host's window loop on the stub core ([`host`]), the state model's cells
//! and inbox ([`cells`]) and the renderer's ([`render`]), and kui-ab
//! (kui-canary), whose are the old core's and are deleted with it. Both
//! read `kui-counters`
//! ([`measure`]); the limits are fixed here, and the gate script builds
//! base's copy of this module on both sides, so a PR cannot set the limits
//! it is judged by.
//!
//! Instructions retired do not depend much on how busy the machine is, so
//! this check runs on a loaded host. Cycles and wall time are recorded
//! beside them and never compared.
//!
//! Exit status of `compare`: 0 pass, 1 a regression seen in both
//! comparisons, 2 the measurement failed (a child crashed, a counter read
//! zero), 3 the workloads differ between the sides (frame or published
//! counts, the workload set), so a person decides.

pub mod cells;
pub mod compare;
pub mod host;
pub mod measure;
pub mod render;

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use compare::{Limits, Round, WorkloadRun};

/// The instruction limit, in percent of base's frame-thread instructions per
/// frame: above the A/A noise with a margin (docs/perf/v2-ab-check.md,
/// "Limits").
const LIMIT_PCT: f64 = 1.0;
/// Allocations per frame head may add: the counts repeat exactly, so any
/// whole allocation per frame fails.
const ALLOCS_PER_FRAME: f64 = 0.5;
/// Bytes per frame head may add (docs/perf/v2-ab-check.md, "Limits").
const BYTES_PER_FRAME: f64 = 64.0;
/// Rounds: even, so each side runs first equally often.
const ROUNDS: usize = 6;

/// The limits every comparison uses. They are fixed in the tool, not taken
/// from the command line: the script runs base's copy of the tool, so a PR
/// cannot loosen the limits it is judged by.
const LIMITS: Limits = Limits {
    instructions: LIMIT_PCT / 100.0,
    allocs_per_frame: ALLOCS_PER_FRAME,
    bytes_per_frame: BYTES_PER_FRAME,
};

/// One measuring tool: its workloads, and how a child of its binary is
/// asked to measure them.
pub struct Tool {
    /// The command's name in help and messages (`kui-ab`,
    /// `kui-render-bench ab`).
    pub name: &'static str,
    /// The arguments that make a child of the binary measure, before its
    /// `--workload` selectors (`["run"]`, `["ab", "run"]`).
    pub run_args: &'static [&'static str],
    /// Every workload name, in report order.
    pub names: fn() -> Vec<String>,
    /// Workloads that are reported and never gate, with the reason.
    pub advisory: &'static [(&'static str, &'static str)],
    /// Measure every workload whose name starts with a selector (all when
    /// there is none), in report order. Process-wide allocation counting is
    /// on when it runs ([`measure_workloads`]).
    pub run: fn(&[String]) -> Vec<WorkloadRun>,
}

impl Tool {
    /// Whether `name` is reported and never gates.
    pub fn is_advisory(&self, name: &str) -> bool {
        self.advisory.iter().any(|(advisory, _)| *advisory == name)
    }
}

#[derive(Parser)]
#[command(about = "Paired base/head comparison of instructions retired per frame.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the workloads.
    List,
    /// Measure the workloads in this process and print them as JSON.
    Run {
        /// Workload name prefixes (`render/`, `grid/`); all when absent.
        #[arg(long = "workload")]
        workloads: Vec<String>,
    },
    /// Run two builds interleaved and compare them.
    Compare(CompareArgs),
}

#[derive(clap::Args, Clone)]
struct CompareArgs {
    /// The base build's binary.
    #[arg(long)]
    base: PathBuf,
    /// The head build's binary.
    #[arg(long)]
    head: PathBuf,
    /// Workload name prefixes; all when absent.
    #[arg(long = "workload")]
    workloads: Vec<String>,
    /// Where to write the rounds and the reports.
    #[arg(long)]
    out_dir: Option<PathBuf>,
    /// History file: one line per workload per comparison is appended.
    #[arg(long, default_value = "target/ab/history.log")]
    log: PathBuf,
    /// How base and head are named in the history (commit ids).
    #[arg(long, default_value = "base")]
    base_label: String,
    #[arg(long, default_value = "head")]
    head_label: String,
}

/// How `compare` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Pass,
    Regression,
    Error,
    NeedsAPerson,
}

impl Status {
    const fn code(self) -> u8 {
        match self {
            Self::Pass => 0,
            Self::Regression => 1,
            Self::Error => 2,
            Self::NeedsAPerson => 3,
        }
    }
}

/// Runs one side's measuring child over the selected workloads.
type ChildRun<'a> = dyn FnMut(Side, &[String]) -> Result<Vec<WorkloadRun>> + 'a;

/// Which build a child run uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Base,
    Head,
}

/// The command line `args` (without the binary's name) of `tool`: `list`,
/// `run` or `compare`. Returns the exit status.
pub fn main<I, T>(tool: &Tool, args: I) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let parsed = Cli::command()
        .name(tool.name)
        .no_binary_name(true)
        .try_get_matches_from(args)
        .and_then(|matches| Cli::from_arg_matches(&matches));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(error) => {
            let code = if error.use_stderr() {
                Status::Error.code()
            } else {
                0
            };
            let _ = error.print();
            return code;
        }
    };
    match try_main(tool, cli.command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}: {error:#}", tool.name);
            Status::Error.code()
        }
    }
}

fn try_main(tool: &Tool, command: Command) -> Result<u8> {
    match command {
        Command::List => {
            for name in (tool.names)() {
                match tool.advisory.iter().find(|(advisory, _)| *advisory == name) {
                    Some((_, why)) => println!("{name} (advisory: {why})"),
                    None => println!("{name}"),
                }
            }
            Ok(Status::Pass.code())
        }
        Command::Run { workloads } => {
            let runs = measure_workloads(tool, &workloads)?;
            println!("{}", serde_json::to_string(&runs)?);
            Ok(Status::Pass.code())
        }
        Command::Compare(args) => {
            let (base, head) = (args.base.clone(), args.head.clone());
            let mut child = |side: Side, workloads: &[String]| match side {
                Side::Base => run_child(&base, tool.run_args, workloads),
                Side::Head => run_child(&head, tool.run_args, workloads),
            };
            let (status, text) = compare_command(tool.name, &args, ROUNDS, &mut child);
            print!("{text}");
            Ok(status.code())
        }
    }
}

/// Measure `tool`'s workloads selected by `selectors`, with process-wide
/// allocation counting on.
///
/// # Errors
///
/// When this binary's global allocator is not `kui-counters`' (its
/// allocations would read zero), or when no workload matches.
pub fn measure_workloads(tool: &Tool, selectors: &[String]) -> Result<Vec<WorkloadRun>> {
    if !kui_counters::alloc::count_process() {
        bail!(
            "this binary's global allocator is not kui_counters::alloc::Counting, so its \
             allocations cannot be counted"
        );
    }
    let runs = (tool.run)(selectors);
    if runs.is_empty() {
        bail!("no workload matches {selectors:?}");
    }
    Ok(runs)
}

/// Run the comparison, and a second one over the workloads the first
/// failed; a regression stands only for a workload that failed in both.
/// Returns the status and everything to print, its lines from the tool
/// `name`. Rounds, reports and the history go to `args.out_dir` and
/// `args.log` as they are made.
fn compare_command(
    name: &str,
    args: &CompareArgs,
    rounds: usize,
    child: &mut ChildRun<'_>,
) -> (Status, String) {
    let mut text = String::new();
    let first = match attempt(name, args, 1, rounds, &args.workloads, child, &mut text) {
        Ok(failing) => failing,
        Err(status) => return (status, text),
    };
    if first.is_empty() {
        return (Status::Pass, text);
    }
    let _ = writeln!(
        text,
        "{name}: {} failed the first comparison; running a second over them",
        first.join(", ")
    );
    let second = match attempt(name, args, 2, rounds, &first, child, &mut text) {
        Ok(failing) => failing,
        Err(status) => return (status, text),
    };
    let both: Vec<&String> = first.iter().filter(|name| second.contains(name)).collect();
    if both.is_empty() {
        let _ = writeln!(
            text,
            "{name}: result: pass (the first comparison's failures did not repeat)"
        );
        (Status::Pass, text)
    } else {
        let failing: Vec<&str> = both.iter().map(|workload| workload.as_str()).collect();
        let _ = writeln!(
            text,
            "{name}: result: FAIL in both comparisons: {}",
            failing.join(", ")
        );
        (Status::Regression, text)
    }
}

/// One comparison: run, judge, report, log. `Ok` carries the failing
/// gating workloads.
fn attempt(
    name: &str,
    args: &CompareArgs,
    number: u32,
    rounds: usize,
    workloads: &[String],
    child: &mut ChildRun<'_>,
    text: &mut String,
) -> Result<Vec<String>, Status> {
    let _ = writeln!(text, "== comparison {number}");
    let rounds_path = args
        .out_dir
        .as_ref()
        .map(|dir| dir.join(format!("rounds-{number}.json")));
    let measured = run_rounds(name, rounds, workloads, child, |done| {
        // Written after every round, so a crash keeps the rounds before it.
        if let Some(path) = &rounds_path {
            let _ = write_file(
                path,
                &serde_json::to_string_pretty(done).unwrap_or_default(),
            );
        }
    });
    let measured = match measured {
        Ok(measured) => measured,
        Err(error) => {
            let _ = writeln!(text, "{name}: {error:#}");
            return Err(Status::Error);
        }
    };
    let rows = match compare::compare(&measured, LIMITS) {
        Ok(rows) => rows,
        Err(mismatch) => {
            let _ = writeln!(text, "{name}: cannot compare: {mismatch}");
            return Err(if mismatch.needs_a_person() {
                Status::NeedsAPerson
            } else {
                Status::Error
            });
        }
    };
    let report = compare::report(&rows, LIMITS, rounds);
    text.push_str(&report);
    if let Some(dir) = &args.out_dir {
        let _ = write_file(&dir.join(format!("report-{number}.txt")), &report);
    }
    let context = format!(
        "unix_s={} base={} head={} comparison={number}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
        args.base_label,
        args.head_label,
    );
    if let Err(error) = append(&args.log, &compare::log_lines(&rows, &context)) {
        let _ = writeln!(text, "{name}: {error:#}");
        return Err(Status::Error);
    }
    Ok(compare::failing(&rows))
}

fn write_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::write(path, contents).with_context(|| format!("writing {}", path.display()))
}

fn append(path: &Path, lines: &str) -> Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(lines.as_bytes()))
        .with_context(|| format!("appending to {}", path.display()))
}

/// Run base and head `rounds` times each: base first in even rounds, head
/// first in odd ones, so neither side always runs on the machine the other
/// just warmed or loaded. `after_round` sees the rounds done so far.
fn run_rounds(
    name: &str,
    rounds: usize,
    workloads: &[String],
    child: &mut ChildRun<'_>,
    mut after_round: impl FnMut(&[Round]),
) -> Result<Vec<Round>> {
    let mut done = Vec::with_capacity(rounds);
    for index in 0..rounds {
        let (base, head) = if index % 2 == 0 {
            let base = child(Side::Base, workloads)?;
            (base, child(Side::Head, workloads)?)
        } else {
            let head = child(Side::Head, workloads)?;
            (child(Side::Base, workloads)?, head)
        };
        done.push(Round { base, head });
        after_round(&done);
        eprintln!("{name}: round {} of {rounds} done", index + 1);
    }
    Ok(done)
}

fn run_child(exe: &Path, run_args: &[&str], workloads: &[String]) -> Result<Vec<WorkloadRun>> {
    let mut command = Process::new(exe);
    // The nano allocator keeps per-CPU state, so its instruction count per
    // allocation depends on which cores the scheduler used; the scalable
    // zone's, with one magazine, does not (A/A: docs/perf/v2-ab-check.md).
    // Both sides run the same allocator, so the comparison stays fair.
    command
        .env("MallocNanoZone", "0")
        .env("MallocMaxMagazines", "1")
        .args(run_args);
    for workload in workloads {
        command.arg("--workload").arg(workload);
    }
    let output = command
        .output()
        .with_context(|| format!("starting {}", exe.display()))?;
    if !output.status.success() {
        bail!(
            "{} run exited with {}: {}",
            exe.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("reading {}'s output", exe.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::compare::tests::run;
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kui-ab-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn args(dir: &Path) -> CompareArgs {
        CompareArgs {
            base: PathBuf::from("base"),
            head: PathBuf::from("head"),
            workloads: Vec::new(),
            out_dir: Some(dir.to_owned()),
            log: dir.join("history.log"),
            base_label: "b".to_owned(),
            head_label: "h".to_owned(),
        }
    }

    /// A fake child: `w0` and `w1`, with head's `w1` costing `head_w1` per
    /// call (one value per call, the last repeated).
    struct Fake {
        calls: Vec<(Side, Vec<String>)>,
        head_w1: Vec<u64>,
    }

    impl Fake {
        fn new(head_w1: &[u64]) -> Self {
            Self {
                calls: Vec::new(),
                head_w1: head_w1.to_vec(),
            }
        }

        fn child(&mut self, side: Side, workloads: &[String]) -> Vec<WorkloadRun> {
            let head_calls = self.calls.iter().filter(|(s, _)| *s == Side::Head).count();
            self.calls.push((side, workloads.to_vec()));
            let w1 = match side {
                Side::Base => 1_000_000,
                Side::Head => self.head_w1[head_calls.min(self.head_w1.len() - 1)],
            };
            [run("w0", 1_000_000, 50), run("w1", w1, 50)]
                .into_iter()
                .filter(|r| {
                    workloads.is_empty() || workloads.iter().any(|w| r.workload.starts_with(w))
                })
                .collect()
        }
    }

    fn compare_with(fake: &mut Fake, dir: &Path) -> (Status, String) {
        compare_command("kui-ab", &args(dir), 6, &mut |side, workloads| {
            Ok(fake.child(side, workloads))
        })
    }

    #[test]
    fn the_exit_codes_are_distinct() {
        let codes = [
            Status::Pass,
            Status::Regression,
            Status::Error,
            Status::NeedsAPerson,
        ]
        .map(Status::code);
        assert_eq!(codes, [0, 1, 2, 3]);
    }

    #[test]
    fn rounds_alternate_which_side_runs_first() {
        let mut fake = Fake::new(&[1_000_000]);
        let rounds =
            run_rounds("kui-ab", 6, &[], &mut |s, w| Ok(fake.child(s, w)), |_| ()).unwrap();
        assert_eq!(rounds.len(), 6);
        let order: Vec<Side> = fake.calls.iter().map(|(side, _)| *side).collect();
        use Side::{Base as B, Head as H};
        assert_eq!(order, [B, H, H, B, B, H, H, B, B, H, H, B]);
    }

    #[test]
    fn equal_sides_pass_with_one_comparison() {
        let dir = scratch_dir("pass");
        let mut fake = Fake::new(&[1_000_000]);
        let (status, text) = compare_with(&mut fake, &dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert_eq!(fake.calls.len(), 12, "one comparison of six rounds");
        let log = std::fs::read_to_string(dir.join("history.log")).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(
            log.contains("base=b head=h comparison=1 workload=w0"),
            "{log}"
        );
        assert!(dir.join("rounds-1.json").exists() && dir.join("report-1.txt").exists());
    }

    #[test]
    fn a_regression_in_both_comparisons_fails_and_names_the_workload() {
        let dir = scratch_dir("regression");
        let mut fake = Fake::new(&[1_050_000]);
        let (status, text) = compare_with(&mut fake, &dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: w1"),
            "{text}"
        );
        assert!(text.contains("== comparison 1") && text.contains("== comparison 2"));
        // The second comparison runs only the failing workload.
        let second: Vec<&Vec<String>> = fake.calls[12..].iter().map(|(_, w)| w).collect();
        assert_eq!(second.len(), 12);
        assert!(second.iter().all(|w| *w == &vec!["w1".to_owned()]));
        let log = std::fs::read_to_string(dir.join("history.log")).unwrap();
        assert_eq!(log.lines().count(), 3, "two rows, then one: {log}");
    }

    #[test]
    fn a_failure_that_does_not_repeat_passes() {
        let dir = scratch_dir("transient");
        // Head's w1 is slow in the first six head calls only.
        let mut slow = vec![1_050_000; 6];
        slow.push(1_000_000);
        let mut fake = Fake::new(&slow);
        let (status, text) = compare_with(&mut fake, &dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert!(text.contains("did not repeat"), "{text}");
    }

    #[test]
    fn a_workload_that_differs_needs_a_person() {
        let dir = scratch_dir("frames");
        let (status, text) = compare_command("kui-ab", &args(&dir), 6, &mut |side, _| {
            let mut w = run("w0", 1_000_000, 50);
            if side == Side::Head {
                w.frames = 99;
            }
            Ok(vec![w])
        });
        assert_eq!(status, Status::NeedsAPerson, "{text}");
        assert!(text.contains("the workload differs"), "{text}");
    }

    #[test]
    fn a_failing_child_is_an_error_and_keeps_the_rounds_before_it() {
        let dir = scratch_dir("crash");
        let mut calls = 0;
        let (status, text) = compare_command("t", &args(&dir), 6, &mut |_, _| {
            calls += 1;
            if calls == 5 {
                bail!("child crashed");
            }
            Ok(vec![run("w0", 1_000_000, 50)])
        });
        assert_eq!(status, Status::Error, "{text}");
        assert!(text.contains("child crashed"), "{text}");
        let kept: Vec<Round> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("rounds-1.json")).unwrap())
                .unwrap();
        assert_eq!(kept.len(), 2);
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn run_child_reports_a_crash_bad_output_and_a_missing_binary() {
        let dir = scratch_dir("child");
        let crash = script(&dir, "crash", "echo boom >&2; exit 101");
        let error = run_child(&crash, &["run"], &[]).unwrap_err().to_string();
        assert!(error.contains("101") && error.contains("boom"), "{error}");
        let junk = script(&dir, "junk", "echo not-json");
        assert!(
            run_child(&junk, &["run"], &[])
                .unwrap_err()
                .to_string()
                .contains("output")
        );
        assert!(run_child(&dir.join("absent"), &["run"], &[]).is_err());
        // The child gets the allocator settings, the tool's run arguments
        // and the workload arguments.
        let echo = script(
            &dir,
            "echo",
            r#"printf '[{"workload":"%s %s %s %s %s","frames":1,"process_instructions":1,"thread_instructions":1,"process_cycles":1,"thread_cycles":1,"allocs":0,"alloc_bytes":0,"wall_ns":1}]' "$MallocNanoZone" "$MallocMaxMagazines" "$1" "$2" "$4""#,
        );
        let runs = run_child(&echo, &["ab", "run"], &["render/".to_owned()]).unwrap();
        assert_eq!(runs[0].workload, "0 1 ab run render/");
    }

    #[test]
    fn the_command_line_parses_without_a_binary_name() {
        let tool = Tool {
            name: "test-tool",
            run_args: &["run"],
            names: Vec::new,
            advisory: &[],
            run: |_| Vec::new(),
        };
        // `list` prints nothing and succeeds; an unknown subcommand is an
        // error.
        assert_eq!(main(&tool, ["list"]), 0);
        assert_eq!(main(&tool, ["bogus"]), Status::Error.code());
        // This test binary installs no counting allocator, so `run`
        // refuses before it measures anything.
        assert_eq!(main(&tool, ["run"]), Status::Error.code());
        let error = measure_workloads(&tool, &[]).unwrap_err().to_string();
        assert!(error.contains("global allocator"), "{error}");
        // The refusal leaves process counting off: it never reads zeros.
        assert!(kui_counters::alloc::process().is_none());
    }
}
