//! The paired before-and-after check of CPU work per frame (`kui-render-bench
//! ab`), and the driver kui-ab shares.
//!
//! `run` measures a tool's workloads in this process and prints one JSON
//! array: per workload, the instructions retired and cycles of the process
//! and of the frame thread, allocations, bytes allocated, wall time and
//! published frames, over its measured frames. `compare` runs two builds of
//! `run` (base and head) as child processes, interleaved round by round,
//! and judges head against base ([`compare`]); a failure is run a second
//! time and stands only when the same workload breaks the same rule again.
//! The renderer's rows are judged by their floor too: a row comparison 1
//! flags on instructions is judged in comparison 2 by its floor (each side's
//! lower quartile, F-484) over both comparisons' rounds, with rounds added
//! while the floor does not replicate; one it flags on off-thread work is
//! judged over both comparisons' rounds by a sign test (F-445). `replay`
//! judges recorded comparisons again with this build's rules.
//! The per-PR timing check builds the two commits and calls `compare` once
//! per tool.
//!
//! Two tools use this driver: `kui-render-bench ab`, whose workloads are the
//! host's window loop on the stub core ([`host`]), the state model's cells
//! and inbox ([`cells`]), the theme's switches and the builder
//! ([`widgets`]), the table's tick ([`table`]), the data worker's steps
//! ([`data`]), the charts' frames ([`chart`]) and the renderer's
//! ([`render`]), and kui-ab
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
//! zero) or could not decide (a floor did not replicate within the most
//! rounds: rerun when the machine is quiet), 3 the workloads differ between
//! the sides (frame or published counts, the workload set), so a person
//! decides.

pub mod cells;
pub mod chart;
pub mod compare;
pub mod data;
pub mod host;
pub mod measure;
mod plant;
pub mod render;
pub mod table;
pub mod widgets;

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use compare::{
    Ceiling, Limits, Round, Rule, Stage, WorkloadRun, describe, judged_by_floor, select,
};

/// The instruction limit, in percent of base's frame-thread instructions per
/// frame: above the A/A noise with a margin (the A/B check notes,
/// "Limits").
const LIMIT_PCT: f64 = 1.0;
/// Allocations per frame head may add: the counts repeat exactly, so any
/// whole allocation per frame fails.
const ALLOCS_PER_FRAME: f64 = 0.5;
/// Bytes per frame head may add (the A/B check notes, "Limits").
const BYTES_PER_FRAME: f64 = 64.0;
/// The floor limit for the renderer's rows, in percent: a floor change above
/// it flags a row in comparison 1 and fails it over the pooled rounds
/// (the A/B check notes, "The floor").
const FLOOR_PCT: f64 = 0.75;
/// How close, in percent of the lower, each side's two lowest readings must
/// be for its floor to be trusted (over the pooled rounds, its floor
/// reading and the next).
const REPLICATE_PCT: f64 = 0.3;
/// Over the pooled rounds, each side's floor is its reading this share of
/// its rounds from the bottom, its lower quartile (F-484): under load some
/// rows' frame-thread counts dip as well as climb (`quads_145k_class_flip`
/// has a level 1.5 % low that one side often catches and the other not),
/// and the lowest reading then read an unchanged build as a cost or could
/// not measure it. Resampled from the recorded A/As and unchanged gates,
/// the quartile refused under 0.1 % of class_flip's unchanged gates (the
/// lowest: 3 to 4 %, and 27 to 28 % could not measure) and 0.2 to 0.4 % of
/// band_tick_busy's (the lowest: 0.1 to 0.2 %, and 24 to 25 % could not
/// measure), and refused a planted +1 % on them in 70 to 98 gates of 100.
/// A low level that holds a quarter or more of one side's rounds and fewer
/// of the other's still reads as the whole gap; the recorded rounds never
/// put it there (the A/B check notes, "The floor").
const POOLED_FLOOR_QUANTILE: f64 = 0.25;
/// The level, in percent, of the sign test that judges a render row's
/// off-thread work over the pooled rounds (F-445): a head whose growth is at
/// most the instruction limit fails it with a chance of at most this,
/// whatever the rounds' noise; a head no slower than base, far less (an A/A
/// reads above the limit in under half its rounds). Over comparison 1's 6
/// and comparison 2's 24 rounds it fails a row when 20 of the 30 read a
/// growth above the limit. 5 % and not 1 %: at 1 % the count let through
/// real costs of 1.5 to 3 % on quiet rows that the old median rule refused
/// (the A/B check notes, "The floor").
const OFF_THREAD_ALPHA_PCT: f64 = 5.0;

/// What a workload over its ceiling means, and the way past it.
fn over_budget(ceiling: &Ceiling) -> String {
    format!(
        "{} is over its budget of {:.0} frame-thread instructions a frame ({}). A change that \
         must cross it raises the bar in src/ab/render.rs (CEILINGS) in the same PR and states \
         `ceiling-change: {} {:.0} -> <new>, <reason>`; its own check still reads base's bar, so \
         it merges only as an override (the A/B check notes, \"The rules\")",
        ceiling.workload, ceiling.bar, ceiling.source, ceiling.workload, ceiling.bar,
    )
}

/// A line for each workload over its ceiling in both comparisons.
fn over_budgets(text: &mut String, name: &str, both: &[(String, Rule)]) {
    for (workload, _) in both.iter().filter(|(_, rule)| *rule == Rule::Ceiling) {
        let ceiling = LIMITS
            .ceilings
            .iter()
            .find(|c| c.workload == workload.as_str());
        if let Some(ceiling) = ceiling {
            let _ = writeln!(text, "{name}: {}", over_budget(ceiling));
        }
    }
}

/// The limits every comparison uses. They are fixed in the tool, not taken
/// from the command line: the script runs base's copy of the tool, so a PR
/// cannot loosen the limits it is judged by.
const LIMITS: Limits = Limits {
    instructions: LIMIT_PCT / 100.0,
    allocs_per_frame: ALLOCS_PER_FRAME,
    bytes_per_frame: BYTES_PER_FRAME,
    floor: FLOOR_PCT / 100.0,
    replicate: REPLICATE_PCT / 100.0,
    pooled_floor_quantile: POOLED_FLOOR_QUANTILE,
    off_thread_alpha: OFF_THREAD_ALPHA_PCT / 100.0,
    ceilings: render::CEILINGS,
};

/// How many rounds each step of a comparison runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    /// Comparison 1. Even, so each side runs first equally often.
    first: usize,
    /// Comparison 2 when no render row's instruction or off-thread rule is
    /// in question.
    second: usize,
    /// Comparison 2 when a render row's instruction rule is: its floor is
    /// then judged over these and comparison 1's rounds together. 24, as for
    /// the off-thread rule, so the pool is first judged at 30 (F-484): at 18
    /// its lower quartile is the 5th reading, which comparison 1's six rounds
    /// alone can set (`quads_145k_class_flip` dips in up to 5 of them), and
    /// a quiet row's quartile is noisier there than its lowest reading.
    floor_second: usize,
    /// Comparison 2 when a render row's off-thread rule is (whatever else
    /// is): its off-thread work is then judged over these and comparison 1's
    /// rounds together, by the sign test (F-445). A count needs more rounds
    /// than a median for the same growth: resampled from the recorded
    /// rounds, 30 refuse a +3 % growth on `render/composite_only` 60 times in
    /// 100 (the A/B check notes compare shorter pools).
    off_thread_second: usize,
    /// Rounds added at a time while a floor does not replicate.
    extend: usize,
    /// The most rounds pooled; a floor that still does not replicate cannot
    /// be measured. 90 (F-484): the lower quartile rarely needs them, and a
    /// gate that cannot measure fails. Each added round runs every row the
    /// pool holds, so they cost about a minute for one short row and far
    /// more when many rows are flagged.
    max_pooled: usize,
}

const PLAN: Plan = Plan {
    first: 6,
    second: 6,
    floor_second: 24,
    off_thread_second: 24,
    extend: 6,
    max_pooled: 90,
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
    /// Judge recorded comparisons again with this build's rules, running
    /// nothing and writing nothing: one line per directory.
    Replay(ReplayArgs),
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

#[derive(clap::Args, Clone)]
struct ReplayArgs {
    /// Comparison directories, each with a rounds-1.json (and the
    /// rounds-2.json and rounds-added.json of the steps it ran).
    #[arg(required = true)]
    dirs: Vec<PathBuf>,
    /// Plant a regression: add this many percent to head's frame-thread
    /// instructions (and the same count to its process total and span) in
    /// every recorded round of the workloads `--inject-workload` names.
    #[arg(long, default_value_t = 0.0)]
    inject_pct: f64,
    /// Workload name prefixes the planted regression applies to.
    #[arg(long = "inject-workload")]
    inject_workloads: Vec<String>,
    /// Plant it as off-thread work: add the same share of head's frame-thread
    /// instructions to its process total and span only, the frame thread left
    /// as it was (F-445: the rule a render row's off-thread work answers to).
    #[arg(long)]
    inject_off_thread: bool,
    /// Print each comparison's whole text after its line.
    #[arg(long)]
    verbose: bool,
}

/// How `compare` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Pass,
    Regression,
    Error,
    NeedsAPerson,
    /// A floor that decides the verdict did not replicate within the most
    /// rounds: the machine was too busy to measure it (never a pass).
    CouldNotMeasure,
}

impl Status {
    const fn code(self) -> u8 {
        match self {
            Self::Pass => 0,
            Self::Regression => 1,
            Self::Error | Self::CouldNotMeasure => 2,
            Self::NeedsAPerson => 3,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Regression => "regression",
            Self::Error => "error",
            Self::NeedsAPerson => "needs-a-person",
            Self::CouldNotMeasure => "could-not-measure",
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
/// `run`, `compare` or `replay`. Returns the exit status.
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
            let record = Record {
                out_dir: args.out_dir.as_deref(),
                log: Some(&args.log),
                base_label: &args.base_label,
                head_label: &args.head_label,
            };
            let mut source = Children {
                name: tool.name,
                child: &mut child,
            };
            let (status, text) =
                compare_command(tool.name, &record, PLAN, &args.workloads, &mut source);
            print!("{text}");
            Ok(status.code())
        }
        Command::Replay(args) => replay(tool.name, &args, &mut std::io::stdout().lock()),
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

/// Where a comparison's evidence goes: its rounds and reports, and the
/// history. A replay records nothing.
struct Record<'a> {
    out_dir: Option<&'a Path>,
    log: Option<&'a Path>,
    base_label: &'a str,
    head_label: &'a str,
}

/// A step of a comparison that measures rounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Comparison 1, over the selected workloads.
    First,
    /// Comparison 2, over the workloads comparison 1 flagged.
    Second,
    /// Rounds added to the pool while a floor does not replicate.
    Added,
}

impl Step {
    /// The rounds file's name, without `.json`.
    const fn file(self) -> &'static str {
        match self {
            Self::First => "rounds-1",
            Self::Second => "rounds-2",
            Self::Added => "rounds-added",
        }
    }
}

/// Where a comparison's rounds come from: the measuring children, or a
/// recorded comparison.
trait Source {
    /// `count` rounds of `step` over `workloads`; `done` sees this call's
    /// rounds so far after each one.
    fn rounds(
        &mut self,
        step: Step,
        count: usize,
        workloads: &[String],
        done: &mut dyn FnMut(&[Round]),
    ) -> Result<Vec<Round>>;
}

/// The measuring children (`compare`).
struct Children<'a, 'b> {
    name: &'a str,
    child: &'a mut ChildRun<'b>,
}

impl Source for Children<'_, '_> {
    fn rounds(
        &mut self,
        _step: Step,
        count: usize,
        workloads: &[String],
        done: &mut dyn FnMut(&[Round]),
    ) -> Result<Vec<Round>> {
        run_rounds(self.name, count, workloads, &mut *self.child, |rounds| {
            done(rounds);
        })
    }
}

/// A recorded comparison (`replay`): each step returns what was recorded
/// for it, whatever count it asks, and fails when that is missing.
struct Recorded {
    first: Vec<Round>,
    second: Option<Vec<Round>>,
    added: Vec<Round>,
    /// Added rounds already returned.
    used: usize,
    /// Steps that returned fewer rounds than the plan asked (an archive from
    /// an older plan): `comparison 2: 6 of 12 rounds`.
    short: Vec<String>,
}

impl Source for Recorded {
    fn rounds(
        &mut self,
        step: Step,
        count: usize,
        workloads: &[String],
        done: &mut dyn FnMut(&[Round]),
    ) -> Result<Vec<Round>> {
        let rounds = match step {
            // Comparison 1 as it ran, over its own selection.
            Step::First => {
                done(&self.first);
                return Ok(self.first.clone());
            }
            Step::Second => select(
                self.second
                    .as_deref()
                    .context("comparison 2 was not recorded")?,
                workloads,
            ),
            Step::Added => {
                let rest = &self.added[self.used.min(self.added.len())..];
                let take = rest[..count.min(rest.len())].to_vec();
                if take.is_empty() {
                    bail!("{} was not recorded", Step::Added.file());
                }
                self.used += take.len();
                select(&take, workloads)
            }
        };
        if rounds.len() < count {
            let what = match step {
                Step::Second => "comparison 2",
                _ => "added rounds",
            };
            self.short
                .push(format!("{what}: {} of {count} rounds", rounds.len()));
        }
        for workload in workloads {
            let on = |side: &[WorkloadRun]| side.iter().any(|run| &run.workload == workload);
            if rounds.is_empty()
                || !rounds
                    .iter()
                    .all(|round| on(&round.base) && on(&round.head))
            {
                bail!("{} of {workload} was not recorded", step.file());
            }
        }
        done(&rounds);
        Ok(rounds)
    }
}

/// Run the comparison: comparison 1, then a second over the workloads it
/// flagged. A regression stands only for a workload that broke the same rule
/// in both. A render row flagged on instructions is judged in comparison 2
/// by its floor over comparison 1's rounds and comparison 2's together, with
/// rounds added while the floor does not replicate (up to `plan.max_pooled`;
/// past it the comparison could not measure). A render row flagged on
/// off-thread work is judged over comparison 1's rounds and comparison 2's
/// together by the sign test ([`Stage::PooledOffThread`]). Returns the status and
/// everything to print, its lines from the tool `name`. Rounds, reports and
/// the history go where `record` says, as they are made.
fn compare_command(
    name: &str,
    record: &Record<'_>,
    plan: Plan,
    workloads: &[String],
    source: &mut dyn Source,
) -> (Status, String) {
    let mut text = String::new();
    let status = comparison(name, record, plan, workloads, source, &mut text)
        .unwrap_or_else(|status| status);
    (status, text)
}

fn comparison(
    name: &str,
    record: &Record<'_>,
    plan: Plan,
    workloads: &[String],
    source: &mut dyn Source,
    text: &mut String,
) -> Result<Status, Status> {
    let _ = writeln!(text, "== comparison 1");
    let rounds_1 = take(
        name,
        record,
        source,
        Step::First,
        plan.first,
        workloads,
        &[],
        text,
    )?;
    let rows_1 = judge(name, record, &rounds_1, Stage::First, "1", text)?;
    let first = compare::failing(&rows_1);
    if first.is_empty() {
        return Ok(Status::Pass);
    }
    let mut flagged: Vec<String> = Vec::new();
    for (workload, _) in &first {
        if !flagged.contains(workload) {
            flagged.push(workload.clone());
        }
    }
    let flagged_on = |rule: Rule| -> Vec<String> {
        flagged
            .iter()
            .filter(|w| judged_by_floor(w) && first.contains(&((*w).clone(), rule)))
            .cloned()
            .collect()
    };
    let by_floor = flagged_on(Rule::Instructions);
    let off_pooled = flagged_on(Rule::OffThread);
    let count = if !off_pooled.is_empty() {
        plan.off_thread_second
    } else if !by_floor.is_empty() {
        plan.floor_second
    } else {
        plan.second
    };
    let _ = writeln!(
        text,
        "{name}: {} failed the first comparison; running a second over them ({count} rounds)",
        describe(&first)
    );
    let _ = writeln!(text, "== comparison 2");
    let rounds_2 = take(
        name,
        record,
        source,
        Step::Second,
        count,
        &flagged,
        &[],
        text,
    )?;
    let rows_2 = judge(name, record, &rounds_2, Stage::Second, "2", text)?;
    let mut second = compare::failing(&rows_2);
    let unmeasured = if by_floor.is_empty() {
        Vec::new()
    } else {
        let pooled = pool(
            name,
            record,
            plan,
            source,
            [&rounds_1, &rounds_2],
            &by_floor,
            text,
        )?;
        second.extend(pooled.failing);
        pooled.unmeasured
    };
    if !off_pooled.is_empty() {
        second.extend(pool_off_thread(
            name,
            record,
            [&rounds_1, &rounds_2],
            &off_pooled,
            text,
        )?);
    }
    let both: Vec<(String, Rule)> = first
        .iter()
        .filter(|pair| second.contains(pair))
        .cloned()
        .collect();
    if !both.is_empty() {
        if !unmeasured.is_empty() {
            let _ = writeln!(
                text,
                "{name}: the floor of {} did not replicate within {} rounds",
                unmeasured.join(", "),
                plan.max_pooled
            );
        }
        over_budgets(text, name, &both);
        let _ = writeln!(
            text,
            "{name}: result: FAIL in both comparisons: {}",
            describe(&both)
        );
        return Ok(Status::Regression);
    }
    if !unmeasured.is_empty() {
        let _ = writeln!(
            text,
            "{name}: result: could not measure: the floor of {} did not replicate within {} \
             rounds (each side's floor reading, {:.0} % of the way up its rounds, and the next \
             must agree within {REPLICATE_PCT:.2} %); rerun when the machine is quiet",
            unmeasured.join(", "),
            plan.max_pooled,
            POOLED_FLOOR_QUANTILE * 100.0,
        );
        return Ok(Status::CouldNotMeasure);
    }
    let _ = writeln!(
        text,
        "{name}: result: pass (the first comparison's failures did not repeat)"
    );
    Ok(Status::Pass)
}

/// Judge the `off_pooled` workloads' off-thread work over `rounds`
/// (comparison 1's and 2's) pooled, by the sign test
/// ([`Stage::PooledOffThread`]); the rules they broke.
fn pool_off_thread(
    name: &str,
    record: &Record<'_>,
    rounds: [&[Round]; 2],
    off_pooled: &[String],
    text: &mut String,
) -> Result<Vec<(String, Rule)>, Status> {
    // F-445: a noisy row's median off-thread growth reads above the limit by chance in one
    // comparison of three (band_tick_busy); 20 of 30 rounds above it, a chance of 4.94 % at
    // most for a head no slower than the limit.
    let pool: Vec<Round> = rounds
        .iter()
        .flat_map(|rounds| select(rounds, off_pooled))
        .collect();
    let _ = writeln!(
        text,
        "== pooled off-thread: {} rounds of {}",
        pool.len(),
        off_pooled.join(", ")
    );
    let rows = judge(
        name,
        record,
        &pool,
        Stage::PooledOffThread,
        "pooled-off-thread",
        text,
    )?;
    Ok(compare::failing(&rows))
}

/// What the pooled rounds found: the rules the trusted floors broke, and the
/// workloads whose floor did not replicate.
struct Pooled {
    failing: Vec<(String, Rule)>,
    unmeasured: Vec<String>,
}

/// Judge the `by_floor` workloads by their floor over `rounds` (comparison
/// 1's and 2's) pooled, adding `plan.extend` rounds at a time while a floor
/// does not replicate, up to `plan.max_pooled`.
fn pool(
    name: &str,
    record: &Record<'_>,
    plan: Plan,
    source: &mut dyn Source,
    rounds: [&[Round]; 2],
    by_floor: &[String],
    text: &mut String,
) -> Result<Pooled, Status> {
    let mut pool: Vec<Round> = rounds.iter().flat_map(|r| select(r, by_floor)).collect();
    let mut added: Vec<Round> = Vec::new();
    loop {
        let rows = compare::compare(&pool, LIMITS, Stage::Pooled)
            .map_err(|mismatch| cannot_compare(name, &mismatch, text))?;
        let loose: Vec<&str> = rows
            .iter()
            .filter(|row| !row.replicated)
            .map(|row| row.workload.as_str())
            .collect();
        if loose.is_empty() || pool.len() >= plan.max_pooled {
            break;
        }
        let more = plan.extend.min(plan.max_pooled - pool.len());
        let _ = writeln!(
            text,
            "{name}: the floor of {} does not replicate over {} rounds (each side's floor \
             reading, {:.0} % of the way up its rounds, and the next must agree within \
             {REPLICATE_PCT:.2} %); adding {more}",
            loose.join(", "),
            pool.len(),
            POOLED_FLOOR_QUANTILE * 100.0,
        );
        let extra = take(
            name,
            record,
            source,
            Step::Added,
            more,
            by_floor,
            &added,
            text,
        )?;
        added.extend(extra.iter().cloned());
        pool.extend(extra);
    }
    let _ = writeln!(
        text,
        "== pooled: {} rounds of {}",
        pool.len(),
        by_floor.join(", ")
    );
    let rows = judge(name, record, &pool, Stage::Pooled, "pooled", text)?;
    // An unreplicated floor is not judged (compare.rs): it neither fails
    // nor passes.
    let unmeasured: Vec<String> = rows
        .iter()
        .filter(|row| row.unmeasured)
        .map(|row| row.workload.clone())
        .collect();
    Ok(Pooled {
        failing: compare::failing(&rows),
        unmeasured,
    })
}

/// Take `count` rounds of `step` from `source`; the step's rounds file
/// (after the rounds `before` it, for added rounds) is rewritten after
/// every round, so a crash keeps the rounds before it.
#[allow(clippy::too_many_arguments)]
fn take(
    name: &str,
    record: &Record<'_>,
    source: &mut dyn Source,
    step: Step,
    count: usize,
    workloads: &[String],
    before: &[Round],
    text: &mut String,
) -> Result<Vec<Round>, Status> {
    let path = record
        .out_dir
        .map(|dir| dir.join(format!("{}.json", step.file())));
    let mut done = |rounds: &[Round]| {
        if let Some(path) = &path {
            let all: Vec<&Round> = before.iter().chain(rounds).collect();
            let _ = write_file(
                path,
                &serde_json::to_string_pretty(&all).unwrap_or_default(),
            );
        }
    };
    source
        .rounds(step, count, workloads, &mut done)
        .map_err(|error| {
            let _ = writeln!(text, "{name}: {error:#}");
            Status::Error
        })
}

/// Judge `rounds` as `stage` reads the rules, then report and log the rows
/// as comparison `number` (`1`, `2`, `pooled` or `pooled-off-thread`).
fn judge(
    name: &str,
    record: &Record<'_>,
    rounds: &[Round],
    stage: Stage,
    number: &str,
    text: &mut String,
) -> Result<Vec<compare::Row>, Status> {
    let rows = compare::compare(rounds, LIMITS, stage)
        .map_err(|mismatch| cannot_compare(name, &mismatch, text))?;
    let report = compare::report(&rows, LIMITS, rounds.len(), stage);
    text.push_str(&report);
    if let Some(dir) = record.out_dir {
        let _ = write_file(&dir.join(format!("report-{number}.txt")), &report);
    }
    if let Some(log) = record.log {
        let context = format!(
            "unix_s={} base={} head={} comparison={number}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
            record.base_label,
            record.head_label,
        );
        if let Err(error) = append(log, &compare::log_lines(&rows, &context)) {
            let _ = writeln!(text, "{name}: {error:#}");
            return Err(Status::Error);
        }
    }
    Ok(rows)
}

fn cannot_compare(name: &str, mismatch: &compare::Mismatch, text: &mut String) -> Status {
    let _ = writeln!(text, "{name}: cannot compare: {mismatch}");
    if mismatch.needs_a_person() {
        Status::NeedsAPerson
    } else {
        Status::Error
    }
}

/// A planted regression for `replay`.
struct Inject {
    pct: f64,
    workloads: Vec<String>,
    /// Off the frame thread: the share goes to the process total and span alone.
    off_thread: bool,
}

impl Inject {
    /// Add the planted share (of head's frame-thread instructions) to head's
    /// runs of the named workloads: to the frame thread and process alike, or,
    /// `off_thread`, to the process total and span alone.
    fn apply(&self, rounds: &mut [Round]) {
        if self.pct == 0.0 {
            return;
        }
        let share = |count: u64| (count as f64 * self.pct / 100.0).round() as u64;
        for round in rounds {
            for run in &mut round.head {
                if !self.workloads.iter().any(|w| run.workload.starts_with(w)) {
                    continue;
                }
                let added = share(run.thread_instructions);
                run.process_instructions += added;
                if !self.off_thread {
                    run.thread_instructions += added;
                }
                if run.span_process_instructions > 0 {
                    run.span_process_instructions += added;
                    if !self.off_thread {
                        run.span_thread_instructions += added;
                    }
                }
            }
        }
    }
}

/// Judge the comparison recorded in `dir` again, with `inject` planted.
fn replay_dir(name: &str, dir: &Path, inject: &Inject) -> Result<(Status, String)> {
    let read = |file: &str| -> Result<Option<Vec<Round>>> {
        let path = dir.join(file);
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display()))
    };
    let mut first = read("rounds-1.json")?
        .with_context(|| format!("{} holds no rounds-1.json", dir.display()))?;
    let mut second = read("rounds-2.json")?;
    let mut added = read("rounds-added.json")?.unwrap_or_default();
    inject.apply(&mut first);
    if let Some(second) = &mut second {
        inject.apply(second);
    }
    inject.apply(&mut added);
    let record = Record {
        out_dir: None,
        log: None,
        base_label: "",
        head_label: "",
    };
    let mut source = Recorded {
        first,
        second,
        added,
        used: 0,
        short: Vec::new(),
    };
    let (status, mut text) = compare_command(name, &record, PLAN, &[], &mut source);
    if !source.short.is_empty() {
        let _ = writeln!(
            text,
            "{name}: replay: a short pool ({}): the archive holds fewer rounds than the plan asks",
            source.short.join(", ")
        );
    }
    Ok((status, text))
}

/// Replay every directory `args` names, a line each (and its whole text
/// with `--verbose`) to `out`. A directory that cannot be read (its rounds
/// deleted, say) gets `status=error` and the rest still replay; the exit
/// status is then [`Status::Error`]'s.
fn replay(name: &str, args: &ReplayArgs, out: &mut dyn std::io::Write) -> Result<u8> {
    // A plant that silently does nothing would read as rules that miss it.
    if !(args.inject_pct.is_finite() && args.inject_pct >= 0.0) {
        bail!(
            "--inject-pct {}: a finite percent, 0 or more",
            args.inject_pct
        );
    }
    if args.inject_pct > 0.0 && args.inject_workloads.is_empty() {
        bail!("--inject-pct needs --inject-workload: the workloads it applies to");
    }
    if args.inject_off_thread && args.inject_pct == 0.0 {
        bail!("--inject-off-thread needs --inject-pct: the share it plants");
    }
    let inject = Inject {
        pct: args.inject_pct,
        workloads: args.inject_workloads.clone(),
        off_thread: args.inject_off_thread,
    };
    let mut status = Status::Pass;
    for dir in &args.dirs {
        match replay_dir(name, dir, &inject) {
            Ok((judged, text)) => {
                writeln!(out, "{}", replay_line(dir, judged, &text))?;
                if args.verbose {
                    write!(out, "{text}")?;
                }
            }
            Err(error) => {
                status = Status::Error;
                writeln!(out, "{}\tstatus=error\t{error:#}", dir.display())?;
            }
        }
    }
    Ok(status.code())
}

/// `dir`, the status (`not-recorded` when a step the rules ask for was not
/// recorded), and the comparison's last result line.
fn replay_line(dir: &Path, status: Status, text: &str) -> String {
    let result = text
        .lines()
        .rev()
        .find(|line| {
            line.contains("result: ")
                || line.contains("was not recorded")
                || line.contains(": cannot compare: ")
        })
        .unwrap_or("no result line");
    let status = if text.contains("was not recorded") {
        "not-recorded"
    } else {
        status.name()
    };
    // A pool shorter than the plan's is said after the result, in brackets.
    let short = text
        .lines()
        .find_map(|line| line.split_once("replay: a short pool (")?.1.split_once(')'))
        .map(|(steps, _)| format!(" [short pool: {steps}]"))
        .unwrap_or_default();
    format!("{}\tstatus={status}\t{result}{short}", dir.display())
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
    // zone's, with one magazine, does not (A/A: the A/B check notes).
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

    /// The comparison over `child`, recorded in `dir`.
    fn compare_in(dir: &Path, child: &mut ChildRun<'_>) -> (Status, String) {
        let log = dir.join("history.log");
        let record = Record {
            out_dir: Some(dir),
            log: Some(&log),
            base_label: "b",
            head_label: "h",
        };
        let mut source = Children {
            name: "kui-ab",
            child,
        };
        compare_command("kui-ab", &record, PLAN, &[], &mut source)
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
        compare_in(dir, &mut |side, workloads| Ok(fake.child(side, workloads)))
    }

    /// A fake child over `workloads` whose runs `make` returns, from the
    /// side, that side's call number (from 0) and the workload.
    struct Scripted<F> {
        calls: Vec<(Side, Vec<String>)>,
        workloads: &'static [&'static str],
        make: F,
    }

    impl<F: FnMut(Side, usize, &str) -> WorkloadRun> Scripted<F> {
        fn new(workloads: &'static [&'static str], make: F) -> Self {
            Self {
                calls: Vec::new(),
                workloads,
                make,
            }
        }

        fn child(&mut self, side: Side, selected: &[String]) -> Vec<WorkloadRun> {
            let call = self.calls.iter().filter(|(s, _)| *s == side).count();
            self.calls.push((side, selected.to_vec()));
            let mut runs = Vec::new();
            for workload in self.workloads {
                if selected.is_empty() || selected.iter().any(|s| workload.starts_with(s.as_str()))
                {
                    runs.push((self.make)(side, call, workload));
                }
            }
            runs
        }

        fn compare_in(&mut self, dir: &Path) -> (Status, String) {
            compare_in(dir, &mut |side, workloads| Ok(self.child(side, workloads)))
        }
    }

    fn read_rounds(path: &Path) -> Vec<Round> {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn the_exit_codes() {
        let codes = [
            Status::Pass,
            Status::Regression,
            Status::Error,
            Status::NeedsAPerson,
            Status::CouldNotMeasure,
        ]
        .map(Status::code);
        assert_eq!(codes, [0, 1, 2, 3, 2]);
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
        let (status, text) = compare_in(&dir, &mut |side, _| {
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
        let (status, text) = compare_in(&dir, &mut |_, _| {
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
        // `replay` needs a directory, and one with rounds in it.
        assert_eq!(main(&tool, ["replay"]), Status::Error.code());
        let empty = scratch_dir("replay-empty");
        assert_eq!(
            main(&tool, ["replay", empty.to_str().unwrap()]),
            Status::Error.code()
        );
        // This test binary installs no counting allocator, so `run`
        // refuses before it measures anything.
        assert_eq!(main(&tool, ["run"]), Status::Error.code());
        let error = measure_workloads(&tool, &[]).unwrap_err().to_string();
        assert!(error.contains("global allocator"), "{error}");
        // The refusal leaves process counting off: it never reads zeros.
        assert!(kui_counters::alloc::process().is_none());
    }

    /// Design 1.4 M2: an open 40-row menu's hover step over 200,000
    /// frame-thread instructions a frame fails twice and is a regression,
    /// though base reads the same; on the bar it passes.
    #[test]
    fn the_band_menu_over_its_ceiling_is_a_regression() {
        let dir = scratch_dir("ceiling-fail");
        // 100 frames a run: 20_000_100 is 200,001 a frame.
        let mut fake = Scripted::new(&["w0", "render/band_menu_40"], |_, _, w| match w {
            "render/band_menu_40" => run(w, 20_000_100, 50),
            _ => run(w, 1_000_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains(
                "kui-ab: result: FAIL in both comparisons: render/band_menu_40 (ceiling)"
            ),
            "{text}"
        );
        // The failure names the budget's source and the way past it.
        assert!(
            text.contains(
                "kui-ab: render/band_menu_40 is over its budget of 200000 frame-thread \
                 instructions a frame (design 1.4 M2). A change that must cross it raises the bar \
                 in src/ab/render.rs (CEILINGS) in the same PR and states `ceiling-change: \
                 render/band_menu_40 200000 -> <new>, <reason>`; its own check still reads base's \
                 bar, so it merges only as an override (the A/B check notes, \"The rules\")"
            ),
            "{text}"
        );
        // Comparison 2 runs six rounds of the row alone.
        assert_eq!(fake.calls.len(), 24, "{text}");
        assert!(
            fake.calls[12..]
                .iter()
                .all(|(_, w)| w == &vec!["render/band_menu_40".to_owned()])
        );
        // Over in comparison 1 only: no regression, and no word of the budget.
        let dir = scratch_dir("ceiling-once");
        let mut fake = Scripted::new(&["w0", "render/band_menu_40"], |_, call, w| match w {
            "render/band_menu_40" if call < 6 => run(w, 20_000_100, 50),
            "render/band_menu_40" => run(w, 20_000_000, 50),
            _ => run(w, 1_000_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert_eq!(fake.calls.len(), 24, "two comparisons: {text}");
        assert!(!text.contains("over its budget"), "{text}");
        let dir = scratch_dir("ceiling-on");
        let mut fake = Scripted::new(&["w0", "render/band_menu_40"], |_, _, w| match w {
            "render/band_menu_40" => run(w, 20_000_000, 50),
            _ => run(w, 1_000_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert_eq!(fake.calls.len(), 12, "one comparison: {text}");
    }

    #[test]
    fn a_render_floor_regression_fails_over_the_pooled_rounds() {
        let dir = scratch_dir("floor-fail");
        let mut fake = Scripted::new(&["w0", "render/a"], |side, _, w| match (side, w) {
            (Side::Head, "render/a") => run(w, 1_020_000, 50),
            _ => run(w, 1_000_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (instructions)"),
            "{text}"
        );
        // Six rounds of both, then 24 of render/a, whose floor replicates
        // at once: 30 pooled.
        assert_eq!(fake.calls.len(), 12 + 48, "{text}");
        assert!(
            fake.calls[12..]
                .iter()
                .all(|(_, w)| w == &vec!["render/a".to_owned()])
        );
        assert_eq!(read_rounds(&dir.join("rounds-2.json")).len(), 24);
        assert!(text.contains("== pooled: 30 rounds of render/a"), "{text}");
        assert!(dir.join("report-pooled.txt").exists());
        assert!(!dir.join("rounds-added.json").exists());
        let log = std::fs::read_to_string(dir.join("history.log")).unwrap();
        assert_eq!(
            log.lines().count(),
            4,
            "two rows, one, then the pool's: {log}"
        );
        assert!(
            log.contains("comparison=pooled workload=render/a") && log.contains("rounds=30"),
            "{log}"
        );
    }

    #[test]
    fn an_unchanged_row_whose_base_dips_in_comparison_1_passes_over_the_pooled_rounds() {
        let dir = scratch_dir("floor-dips");
        // Base reads 1.1 % low in 4 of comparison 1's 6 rounds and never after, head never:
        // comparison 1's lowest readings flag the row, and the pool's lower quartile
        // (POOLED_FLOOR_QUANTILE: the 8th lowest of 30) reads through the dips and passes it.
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base if call < 4 => run(w, 989_000, 50),
            _ => run(w, 1_000_000 + (call % 5) as u64 * 200, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert!(
            text.contains("running a second over them (24 rounds)"),
            "{text}"
        );
        assert!(text.contains("== pooled: 30 rounds of render/a"), "{text}");
        assert!(!text.contains("; adding"), "{text}");
        assert_eq!(fake.calls.len(), 2 * 30, "{text}");
        // The same rounds with head 1 % dearer throughout: refused.
        let dir = scratch_dir("floor-dips-cost");
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base if call < 4 => run(w, 989_000, 50),
            Side::Base => run(w, 1_000_000 + (call % 5) as u64 * 200, 50),
            Side::Head => run(w, (1_000_000 + (call % 5) as u64 * 200) * 101 / 100, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (instructions)"),
            "{text}"
        );
    }

    #[test]
    fn a_floor_that_does_not_replicate_adds_rounds_and_then_cannot_measure() {
        let dir = scratch_dir("floor-loose");
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base => run(w, 1_000_000, 50),
            // Each head reading 1 % above the last: no two of its readings agree.
            Side::Head => run(w, 1_020_000 + 10_000 * call as u64, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::CouldNotMeasure, "{text}");
        assert_eq!(status.code(), 2);
        assert_eq!(
            fake.calls.len(),
            2 * 90,
            "6, 24, then 6 at a time up to 90: {text}"
        );
        assert_eq!(text.matches("; adding 6").count(), 10, "{text}");
        assert!(
            text.contains("kui-ab: result: could not measure: the floor of render/a"),
            "{text}"
        );
        assert!(text.contains("rerun when the machine is quiet"), "{text}");
        assert!(
            text.contains("each side's floor reading, 25 % of the way up its rounds, and the next"),
            "{text}"
        );
        assert_eq!(read_rounds(&dir.join("rounds-added.json")).len(), 60);
        // The pooled report and the history say "not measured", never FAIL,
        // for the floor the gate did not judge.
        let pooled = std::fs::read_to_string(dir.join("report-pooled.txt")).unwrap();
        assert!(
            pooled.contains("not measured (the floor did not replicate): render/a"),
            "{pooled}"
        );
        assert!(
            pooled.contains("result: not measured (1 of 1 workloads)"),
            "{pooled}"
        );
        assert!(!pooled.contains("FAIL"), "{pooled}");
        let history = std::fs::read_to_string(dir.join("history.log")).unwrap();
        let line = history
            .lines()
            .find(|line| line.contains("comparison=pooled"))
            .unwrap();
        assert!(line.ends_with("verdict=not-measured"), "{line}");
    }

    #[test]
    fn a_floor_that_replicates_after_added_rounds_is_judged() {
        let dir = scratch_dir("floor-late");
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base => run(w, 1_000_000, 50),
            // Each head reading 10,000 above the last over the first 30
            // rounds, then 1_020_000 again: head's lower quartile is loose at
            // 30 (its 8th lowest, 1_090_000, and the 9th 0.9 % apart) and at
            // 36 (the 9th, 1_040_000), and trusted at 42 (the 11th, among
            // thirteen at 1_020_000).
            Side::Head if call < 30 => run(w, 1_020_000 + 10_000 * call as u64, 50),
            Side::Head => run(w, 1_020_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert_eq!(fake.calls.len(), 2 * 42, "{text}");
        assert_eq!(text.matches("; adding 6").count(), 2, "{text}");
        assert!(text.contains("== pooled: 42 rounds of render/a"), "{text}");
    }

    #[test]
    fn a_standing_regression_wins_over_a_floor_that_does_not_replicate() {
        let dir = scratch_dir("floor-and-regression");
        let mut fake = Scripted::new(&["w1", "render/a"], |side, call, w| match (side, w) {
            (Side::Base, _) => run(w, 1_000_000, 50),
            (Side::Head, "w1") => run(w, 1_050_000, 50),
            (Side::Head, _) => run(w, 1_020_000 + 10_000 * call as u64, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: the floor of render/a did not replicate within 90 rounds"),
            "{text}"
        );
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: w1 (instructions)"),
            "{text}"
        );
    }

    #[test]
    fn an_unreplicated_floor_under_the_limit_cannot_measure_and_never_passes() {
        let dir = scratch_dir("floor-under");
        // Two of head's rounds in three read 3 % above base, the third 0.5 % less each time
        // from base's level down: flagged by the median, head's lower quartile below base's
        // (the floor change is negative), and its readings there 1.5 % apart, never trusted.
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base => run(w, 1_000_000, 50),
            Side::Head if call % 3 == 0 => run(w, 1_000_000 - 5_000 * call as u64, 50),
            Side::Head => run(w, 1_030_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::CouldNotMeasure, "{text}");
        assert_eq!(fake.calls.len(), 2 * 90, "{text}");
        let pooled = std::fs::read_to_string(dir.join("report-pooled.txt")).unwrap();
        assert!(
            pooled.contains("result: not measured (1 of 1 workloads)") && !pooled.contains("pass"),
            "{pooled}"
        );
    }

    /// A render row's run, 200,000 frame-thread instructions a frame (a render
    /// row's size; the 1 % off-thread limit is then 2,000 a frame), with `off`
    /// instructions in all off the frame thread.
    fn off_thread_run(w: &str, off: u64) -> WorkloadRun {
        let mut r = run(w, 20_000_000, 50);
        r.process_instructions += off;
        r
    }

    #[test]
    fn an_off_thread_flag_on_a_render_row_is_judged_over_the_pooled_rounds() {
        let dir = scratch_dir("render-off-thread");
        // 5 % of head's frame thread moved off it (10,000 a frame), every round.
        let mut fake = Scripted::new(&["render/a"], |side, _, w| match side {
            Side::Base => off_thread_run(w, 0),
            Side::Head => off_thread_run(w, 1_000_000),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (off-thread)"),
            "{text}"
        );
        // Six rounds, then 24, judged together: 30 rounds, all above the bar.
        assert_eq!(fake.calls.len(), 12 + 48, "{text}");
        assert_eq!(read_rounds(&dir.join("rounds-2.json")).len(), 24);
        assert!(
            text.contains("== pooled off-thread: 30 rounds of render/a"),
            "{text}"
        );
        assert!(
            text.contains("30 of 30 rounds read an off-thread growth"),
            "{text}"
        );
        assert!(dir.join("report-pooled-off-thread.txt").exists());
        // No floor pool: the row's instructions never broke a rule.
        assert!(!text.contains("== pooled: "), "{text}");
        assert!(!dir.join("report-pooled.txt").exists());
        let log = std::fs::read_to_string(dir.join("history.log")).unwrap();
        let line = log
            .lines()
            .find(|line| line.contains("comparison=pooled-off-thread"))
            .unwrap_or_else(|| panic!("{log}"));
        assert!(line.contains("off_thread_above=30/30"), "{line}");
        assert!(line.contains("rounds=30"), "{line}");
    }

    /// Head's off-thread growth in round `call`: 5 % of the frame thread above
    /// base, or 5 % below it, in a fixed order: comparison 1 holds 4 above of 6
    /// (its median is +5 %), comparison 2 13 of 24 (its median +5 % too), the
    /// pool 17 of 30.
    fn noisy_off(call: usize) -> i64 {
        const ABOVE: [bool; 30] = [
            true, false, true, true, false, true, // comparison 1
            true, false, true, false, true, true, false, true, false, true, false,
            true, // 7 of 12
            false, true, true, false, true, false, true, false, true, true, false,
            false, // 6 of 12
        ];
        if ABOVE[call.min(29)] {
            1_000_000
        } else {
            -1_000_000
        }
    }

    #[test]
    fn a_noisy_off_thread_flag_the_pool_does_not_confirm_passes() {
        let dir = scratch_dir("render-off-thread-noise");
        // Base's own off-thread work, 10 % of its frame thread, so head can read below it.
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base => off_thread_run(w, 2_000_000),
            Side::Head => off_thread_run(w, (2_000_000 + noisy_off(call)) as u64),
        });
        let (status, text) = fake.compare_in(&dir);
        // Comparison 2's median alone breaks the rule again (the old rule's chance refusal);
        // the pool's count does not.
        assert_eq!(status, Status::Pass, "{text}");
        assert!(
            text.contains("kui-ab: render/a (off-thread) failed the first comparison"),
            "{text}"
        );
        assert!(
            text.contains("17 of 30 rounds read an off-thread growth"),
            "{text}"
        );
        assert!(
            text.contains("the rule fails it at 20 (a one-sided sign test at 5.00 %)"),
            "{text}"
        );
        assert!(text.contains("did not repeat"), "{text}");
    }

    #[test]
    fn a_planted_off_thread_slowdown_under_noise_is_refused() {
        let dir = scratch_dir("render-off-thread-plant");
        // The noise above, and 7.5 % of the frame thread planted off it: every round reads
        // at least +2.5 %, over the 1 % limit the pool counts against.
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Base => off_thread_run(w, 2_000_000),
            Side::Head => off_thread_run(w, (2_000_000 + 1_500_000 + noisy_off(call)) as u64),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("30 of 30 rounds read an off-thread growth"),
            "{text}"
        );
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (off-thread)"),
            "{text}"
        );
    }

    #[test]
    fn a_real_cost_just_over_the_limit_is_flagged_and_refused() {
        let dir = scratch_dir("render-off-thread-over-the-limit");
        // F-333's case: +1.3 % of the frame thread, every round. F-192's allowance (3,032 a
        // frame, 1.516 % of this row) let comparison 1 pass it; the limit flags it, and the pool
        // refuses it.
        let mut fake = Scripted::new(&["render/a"], |side, _, w| match side {
            Side::Base => off_thread_run(w, 0),
            Side::Head => off_thread_run(w, 260_000),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("30 of 30 rounds read an off-thread growth above its bar (+1.000 %)"),
            "{text}"
        );
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (off-thread)"),
            "{text}"
        );
    }

    #[test]
    fn a_host_rows_off_thread_work_is_still_judged_on_comparison_2() {
        let dir = scratch_dir("host-off-thread");
        let mut fake = Scripted::new(&["host/a"], |side, _, w| match side {
            Side::Base => off_thread_run(w, 0),
            Side::Head => off_thread_run(w, 1_000_000),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: host/a (off-thread)"),
            "{text}"
        );
        // Six rounds and six: no pool of either kind.
        assert_eq!(fake.calls.len(), 12 + 12, "{text}");
        assert!(!text.contains("== pooled"), "{text}");
    }

    #[test]
    fn a_render_row_flagged_on_both_rules_gets_both_pools() {
        let dir = scratch_dir("render-both");
        // Head's frame thread 2 % above base's, and 5 % of base's frame thread off it.
        let mut fake = Scripted::new(&["render/a"], |side, _, w| match side {
            Side::Base => off_thread_run(w, 0),
            Side::Head => {
                let mut r = run(w, 20_400_000, 50);
                r.process_instructions += 1_000_000;
                r
            }
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains(
                "kui-ab: result: FAIL in both comparisons: render/a (instructions+off-thread)"
            ),
            "{text}"
        );
        assert_eq!(fake.calls.len(), 12 + 48, "{text}");
        assert!(text.contains("== pooled: 30 rounds of render/a"), "{text}");
        assert!(
            text.contains("== pooled off-thread: 30 rounds of render/a"),
            "{text}"
        );
    }

    /// A render row's run with an unreplicated floor (base 200,000 a frame; head's round 0 the
    /// same, every later round 3 % and more above it, 1 % more each) and head's off-thread work
    /// `off` above base's 10 %.
    fn floor_loose_run(side: Side, call: usize, w: &str, off: i64) -> WorkloadRun {
        let thread = match side {
            Side::Head if call > 0 => 20_600_000 + 200_000 * call as u64,
            _ => 20_000_000,
        };
        let mut r = run(w, thread, 50);
        r.process_instructions += match side {
            Side::Base => 2_000_000,
            Side::Head => (2_000_000 + off) as u64,
        };
        r
    }

    #[test]
    fn an_off_thread_pool_that_passes_beside_an_unreplicated_floor_cannot_measure() {
        // The motion gallery's case: the off-thread pool clears the row (17 of 30), so what is
        // left is a floor that never replicates: could not measure, never a pass.
        let dir = scratch_dir("render-off-thread-floor-loose");
        let mut fake = Scripted::new(&["render/a"], |side, call, w| {
            floor_loose_run(side, call, w, noisy_off(call))
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::CouldNotMeasure, "{text}");
        assert!(
            text.contains("kui-ab: render/a (instructions+off-thread) failed the first comparison"),
            "{text}"
        );
        // Comparison 2's 24 rounds fill the floor pool to 30, and 60 are added.
        assert_eq!(fake.calls.len(), 2 * 90, "{text}");
        assert!(
            text.contains("17 of 30 rounds read an off-thread growth"),
            "{text}"
        );
        assert!(
            text.contains(
                "kui-ab: result: could not measure: the floor of render/a did not replicate \
                 within 90 rounds"
            ),
            "{text}"
        );
        // The same floor beside an off-thread cost the pool confirms is a regression.
        let dir = scratch_dir("render-off-thread-floor-loose-cost");
        let mut fake = Scripted::new(&["render/a"], |side, call, w| {
            floor_loose_run(side, call, w, 1_000_000)
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("kui-ab: the floor of render/a did not replicate within 90 rounds"),
            "{text}"
        );
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (off-thread)"),
            "{text}"
        );
    }

    #[test]
    fn a_host_row_beside_a_render_off_thread_flag_is_judged_on_comparison_2s_24_rounds() {
        let dir = scratch_dir("host-beside-render-off-thread");
        // host/a moves 5 % of its frame thread off it in every round; render/b's off-thread
        // noise is flagged in comparison 1 and cleared by its pool (17 of 30).
        let mut fake = Scripted::new(&["host/a", "render/b"], |side, call, w| match (side, w) {
            (Side::Base, "host/a") => off_thread_run(w, 0),
            (Side::Head, "host/a") => off_thread_run(w, 1_000_000),
            (Side::Base, _) => off_thread_run(w, 2_000_000),
            (Side::Head, _) => off_thread_run(w, (2_000_000 + noisy_off(call)) as u64),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Regression, "{text}");
        assert_eq!(fake.calls.len(), 12 + 48, "{text}");
        assert_eq!(read_rounds(&dir.join("rounds-2.json")).len(), 24);
        assert!(
            text.contains("== pooled off-thread: 30 rounds of render/b"),
            "{text}"
        );
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: host/a (off-thread)"),
            "{text}"
        );
    }

    /// Head's off-thread growth in round `call`, +5 % or -5 % of the frame thread: comparison 1
    /// holds 4 above of 6 (so it flags the row), and `above` of the 30 pooled rounds are.
    fn counted_off(call: usize, above: usize) -> i64 {
        const FIRST: [bool; 6] = [true, false, true, true, false, true];
        let up = if call < 6 {
            FIRST[call]
        } else {
            call - 6 < above - 4
        };
        if up { 1_000_000 } else { -1_000_000 }
    }

    #[test]
    fn the_pool_fails_a_row_at_20_of_30_rounds_and_passes_it_at_19() {
        for (above, status) in [(19, Status::Pass), (20, Status::Regression)] {
            let dir = scratch_dir(&format!("render-off-thread-{above}-of-30"));
            let mut fake = Scripted::new(&["render/a"], move |side, call, w| match side {
                Side::Base => off_thread_run(w, 2_000_000),
                Side::Head => off_thread_run(w, (2_000_000 + counted_off(call, above)) as u64),
            });
            let (got, text) = fake.compare_in(&dir);
            assert_eq!(got, status, "{text}");
            assert!(
                text.contains(&format!(
                    "{above} of 30 rounds read an off-thread growth above its bar"
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn a_render_floor_flag_that_does_not_repeat_passes() {
        let dir = scratch_dir("floor-transient");
        // Head's floor is +1 % in comparison 1 only.
        let mut fake = Scripted::new(&["render/a"], |side, call, w| match side {
            Side::Head if call < 6 => run(w, 1_010_000, 50),
            _ => run(w, 1_000_000, 50),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert!(text.contains("did not repeat"), "{text}");
    }

    #[test]
    fn the_same_rule_must_break_in_both_comparisons() {
        let dir = scratch_dir("same-rule");
        // w1 breaks the instruction rule in comparison 1, and only the
        // allocation rule in comparison 2: no rule broke in both.
        let mut fake = Scripted::new(&["w1"], |side, call, w| match side {
            Side::Base => run(w, 1_000_000, 50),
            Side::Head if call < 6 => run(w, 1_050_000, 50),
            Side::Head => run(w, 1_000_000, 500),
        });
        let (status, text) = fake.compare_in(&dir);
        assert_eq!(status, Status::Pass, "{text}");
        assert!(
            text.contains("kui-ab: w1 (instructions) failed the first comparison"),
            "{text}"
        );
        assert!(text.contains("FAIL allocations"), "{text}");
        assert!(text.contains("did not repeat"), "{text}");
    }

    #[test]
    fn a_replay_judges_the_recorded_rounds_the_same_way() {
        let dir = scratch_dir("replay");
        let mut fake = Scripted::new(&["w0", "render/a"], |side, _, w| match (side, w) {
            (Side::Head, "render/a") => run(w, 1_020_000, 50),
            _ => run(w, 1_000_000, 50),
        });
        let (measured, _) = fake.compare_in(&dir);
        let none = Inject {
            pct: 0.0,
            workloads: Vec::new(),
            off_thread: false,
        };
        let (status, text) = replay_dir("kui-ab", &dir, &none).unwrap();
        assert_eq!(
            (measured, status),
            (Status::Regression, Status::Regression),
            "{text}"
        );
        let line = replay_line(&dir, status, &text);
        assert!(
            line.ends_with("\tstatus=regression\tkui-ab: result: FAIL in both comparisons: render/a (instructions)"),
            "{line}"
        );
    }

    #[test]
    fn a_replay_refuses_a_plant_that_would_do_nothing() {
        for (pct, workloads) in [
            (1.0, Vec::new()),
            (-1.0, vec!["render/".to_owned()]),
            (f64::NAN, vec!["render/".to_owned()]),
            (f64::INFINITY, vec!["render/".to_owned()]),
        ] {
            let args = ReplayArgs {
                dirs: vec![PathBuf::from("/nonexistent")],
                inject_pct: pct,
                inject_workloads: workloads,
                inject_off_thread: false,
                verbose: false,
            };
            let mut out = Vec::new();
            assert!(replay("kui-ab", &args, &mut out).is_err(), "{pct}");
            assert!(out.is_empty(), "{pct}");
        }
        // An off-thread plant of nothing.
        let args = ReplayArgs {
            dirs: vec![PathBuf::from("/nonexistent")],
            inject_pct: 0.0,
            inject_workloads: vec!["render/".to_owned()],
            inject_off_thread: true,
            verbose: false,
        };
        let error = replay("kui-ab", &args, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--inject-off-thread needs --inject-pct"),
            "{error}"
        );
    }

    #[test]
    fn a_replay_line_shows_a_comparison_that_cannot_be_made() {
        let text = "kui-ab: comparison 1\nkui-ab: cannot compare: base ran w0, head ran w1\n";
        let line = replay_line(Path::new("d"), Status::NeedsAPerson, text);
        assert!(
            line.ends_with("\tkui-ab: cannot compare: base ran w0, head ran w1"),
            "{line}"
        );
    }

    #[test]
    fn a_replay_goes_past_a_directory_it_cannot_read() {
        let dir = scratch_dir("replay-past");
        let mut fake = Scripted::new(&["w0"], |_, _, w| run(w, 1_000_000, 50));
        assert_eq!(fake.compare_in(&dir).0, Status::Pass);
        let empty = scratch_dir("replay-past-empty");
        let args = ReplayArgs {
            dirs: vec![empty.clone(), dir.clone()],
            inject_pct: 0.0,
            inject_workloads: Vec::new(),
            inject_off_thread: false,
            verbose: false,
        };
        let mut out = Vec::new();
        assert_eq!(
            replay("kui-ab", &args, &mut out).unwrap(),
            Status::Error.code()
        );
        let out = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(
            lines[0].starts_with(&format!("{}\tstatus=error\t", empty.display()))
                && lines[0].ends_with("holds no rounds-1.json"),
            "{out}"
        );
        assert!(
            lines[1].starts_with(&format!("{}\tstatus=pass\t", dir.display())),
            "{out}"
        );
    }

    #[test]
    fn a_replay_plants_a_regression_and_says_what_was_not_recorded() {
        let dir = scratch_dir("replay-plant");
        let mut fake = Scripted::new(&["w0", "render/a"], |_, _, w| run(w, 1_000_000, 50));
        assert_eq!(fake.compare_in(&dir).0, Status::Pass);
        std::fs::remove_file(dir.join("history.log")).unwrap();
        let before: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let plant = Inject {
            pct: 2.0,
            workloads: vec!["render/".to_owned()],
            off_thread: false,
        };
        let (status, text) = replay_dir("kui-ab", &dir, &plant).unwrap();
        assert_eq!(status, Status::Error, "{text}");
        assert!(
            text.contains("render/a (instructions) failed the first comparison"),
            "{text}"
        );
        let line = replay_line(&dir, status, &text);
        assert!(line.contains("\tstatus=not-recorded\t"), "{line}");
        assert!(line.ends_with("comparison 2 was not recorded"), "{line}");
        // An archive whose comparison 2 holds fewer rounds than the plan
        // asks is judged on what it holds, and the line says so.
        let mut second = read_rounds(&dir.join("rounds-1.json"));
        second.truncate(4);
        std::fs::write(
            dir.join("rounds-2.json"),
            serde_json::to_string(&second).unwrap(),
        )
        .unwrap();
        let (status, text) = replay_dir("kui-ab", &dir, &plant).unwrap();
        let line = replay_line(&dir, status, &text);
        assert!(
            line.ends_with(" [short pool: comparison 2: 4 of 24 rounds]"),
            "{line}"
        );
        std::fs::remove_file(dir.join("rounds-2.json")).unwrap();
        // A replay writes nothing.
        let after: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(before, after);
        // The plant adds to head's frame thread and process alike.
        let mut rounds = read_rounds(&dir.join("rounds-1.json"));
        plant.apply(&mut rounds);
        let planted = &rounds[0].head[1];
        assert_eq!(planted.workload, "render/a");
        assert_eq!(
            (planted.thread_instructions, planted.process_instructions),
            (1_020_000, 1_020_000)
        );
        assert_eq!(rounds[0].head[0].thread_instructions, 1_000_000);
        assert_eq!(rounds[0].base[1].thread_instructions, 1_000_000);
        // An off-thread plant adds to the process total alone (and the span, when recorded).
        let off = Inject {
            off_thread: true,
            ..plant
        };
        let mut rounds = read_rounds(&dir.join("rounds-1.json"));
        off.apply(&mut rounds);
        let planted = &rounds[0].head[1];
        assert_eq!(
            (planted.thread_instructions, planted.process_instructions),
            (1_000_000, 1_020_000)
        );
    }

    /// A render row's run read over its whole span, as every real render row is: `thread` on
    /// the frame thread (and the span's), and `off` more in the span's process.
    fn span_run(w: &str, thread: u64, off: u64) -> WorkloadRun {
        let mut r = run(w, thread, 50);
        r.span_thread_instructions = thread;
        r.span_process_instructions = thread + off;
        r
    }

    #[test]
    fn a_replay_plants_off_thread_work_in_the_span_and_the_pool_refuses_it() {
        let dir = scratch_dir("replay-off-thread-span");
        let mut fake = Scripted::new(&["render/a"], |_, _, w| span_run(w, 20_000_000, 2_000_000));
        assert_eq!(fake.compare_in(&dir).0, Status::Pass);
        let first = read_rounds(&dir.join("rounds-1.json"));
        // An off-thread plant adds to the process and the span's process; one on the frame
        // thread adds to both threads too, so the span's off-thread work stays.
        let off = Inject {
            pct: 5.0,
            workloads: vec!["render/".to_owned()],
            off_thread: true,
        };
        let on = Inject {
            off_thread: false,
            workloads: off.workloads.clone(),
            ..off
        };
        let counts = |inject: &Inject| {
            let mut rounds = first.clone();
            inject.apply(&mut rounds);
            let head = &rounds[0].head[0];
            (
                head.thread_instructions,
                head.process_instructions,
                head.span_thread_instructions,
                head.span_process_instructions,
            )
        };
        assert_eq!(
            counts(&off),
            (20_000_000, 21_000_000, 20_000_000, 23_000_000)
        );
        assert_eq!(
            counts(&on),
            (21_000_000, 21_000_000, 21_000_000, 23_000_000)
        );
        // End to end over a recorded comparison 2 of the plan's 24 rounds: comparison 1 flags
        // the planted span, and the pool counts all 30 rounds above the limit.
        let second: Vec<Round> = first.iter().cycle().take(24).cloned().collect();
        std::fs::write(
            dir.join("rounds-2.json"),
            serde_json::to_string(&second).unwrap(),
        )
        .unwrap();
        let (status, text) = replay_dir("kui-ab", &dir, &off).unwrap();
        assert_eq!(status, Status::Regression, "{text}");
        assert!(
            text.contains("30 of 30 rounds read an off-thread growth"),
            "{text}"
        );
        assert!(
            text.contains("kui-ab: result: FAIL in both comparisons: render/a (off-thread)"),
            "{text}"
        );
    }
}
