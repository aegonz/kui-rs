//! `kui-ab`: a paired before-and-after check of CPU work per frame.
//!
//! `run` measures the workloads (`workloads.rs`) in this process and prints
//! one JSON array: per workload, the instructions retired and cycles of the
//! process and of the frame-loop thread, allocations, bytes allocated and
//! wall time, over its measured frames. `compare` runs two builds of `run`
//! (base and head) as child processes, interleaved round by round, and
//! fails when head needs more instructions per frame than base by more
//! than the limit on any workload (`compare.rs`). `scripts/v2-ab-check.sh`
//! builds the two commits and calls `compare`; docs/perf/v2-ab-check.md
//! says what the numbers mean.
//!
//! Instructions retired do not depend on how busy the machine is, so this
//! check runs on a loaded host. Cycles and wall time are recorded beside
//! them and never compared.

mod compare;
mod counters;
mod workloads;

use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use compare::{Limits, Round, Scope, WorkloadRun};

/// Counting allocator: allocations per frame are exact.
#[global_allocator]
static ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

/// The default instruction limit, in percent: above the A/A noise with a
/// margin (docs/perf/v2-ab-check.md, "Threshold").
const DEFAULT_LIMIT_PCT: f64 = 1.0;
/// The default allocation limit, in percent (docs/perf/v2-ab-check.md).
const DEFAULT_ALLOC_LIMIT_PCT: f64 = 0.5;

#[derive(Parser)]
#[command(
    name = "kui-ab",
    about = "Paired base/head comparison of instructions retired per frame.",
    version
)]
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
        /// Workload name prefixes (`grid/`, `rs07/wheel`); all when absent.
        #[arg(long = "workload")]
        workloads: Vec<String>,
    },
    /// Run two builds interleaved and compare them.
    Compare {
        /// The base build's `kui-ab`.
        #[arg(long)]
        base: PathBuf,
        /// The head build's `kui-ab`.
        #[arg(long)]
        head: PathBuf,
        /// Rounds; each runs both builds once, in alternating order.
        #[arg(long, default_value_t = 5)]
        rounds: usize,
        /// Instruction limit in percent of base.
        #[arg(long, default_value_t = DEFAULT_LIMIT_PCT)]
        limit_pct: f64,
        /// Allocation limit in percent of base.
        #[arg(long, default_value_t = DEFAULT_ALLOC_LIMIT_PCT)]
        alloc_limit_pct: f64,
        /// Which instruction count gates.
        #[arg(long, value_enum, default_value_t = Scope::Thread)]
        scope: Scope,
        /// Workload name prefixes; all when absent.
        #[arg(long = "workload")]
        workloads: Vec<String>,
        /// Where to write `rounds.json` and `report.txt`.
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    match try_main() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("kui-ab: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn try_main() -> Result<ExitCode> {
    match Cli::parse().command {
        Command::List => {
            for name in workloads::names() {
                match workloads::ADVISORY
                    .iter()
                    .find(|(advisory, _)| *advisory == name)
                {
                    Some((_, why)) => println!("{name} (advisory: {why})"),
                    None => println!("{name}"),
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Run { workloads } => {
            let runs = workloads::run(&workloads);
            if runs.is_empty() {
                bail!("no workload matches {workloads:?}");
            }
            println!("{}", serde_json::to_string(&runs)?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Compare {
            base,
            head,
            rounds,
            limit_pct,
            alloc_limit_pct,
            scope,
            workloads,
            out_dir,
        } => {
            if rounds == 0 {
                bail!("--rounds must be at least 1");
            }
            let limits = Limits {
                instructions: limit_pct / 100.0,
                allocations: alloc_limit_pct / 100.0,
                scope,
            };
            let measured = run_rounds(&base, &head, rounds, &workloads)?;
            let rows = compare::compare(&measured, limits).map_err(|m| anyhow::anyhow!("{m}"))?;
            let text = compare::report(&rows, limits, rounds);
            print!("{text}");
            if let Some(dir) = out_dir {
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
                std::fs::write(
                    dir.join("rounds.json"),
                    serde_json::to_string_pretty(&measured)?,
                )?;
                std::fs::write(dir.join("report.txt"), &text)?;
            }
            Ok(if rows.iter().any(compare::Row::fails) {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

/// Run base and head `rounds` times each: base first in even rounds, head
/// first in odd ones, so neither side always runs on the machine the other
/// just warmed or loaded.
fn run_rounds(base: &Path, head: &Path, rounds: usize, workloads: &[String]) -> Result<Vec<Round>> {
    (0..rounds)
        .map(|index| {
            let (base_runs, head_runs) = if index % 2 == 0 {
                let b = run_child(base, workloads)?;
                (b, run_child(head, workloads)?)
            } else {
                let h = run_child(head, workloads)?;
                (run_child(base, workloads)?, h)
            };
            eprintln!("kui-ab: round {} of {rounds} done", index + 1);
            Ok(Round {
                base: base_runs,
                head: head_runs,
            })
        })
        .collect()
}

fn run_child(exe: &Path, workloads: &[String]) -> Result<Vec<WorkloadRun>> {
    let mut command = Process::new(exe);
    // The nano allocator keeps per-CPU state, so its instruction count per
    // allocation depends on which cores the scheduler used; the scalable
    // zone's, with one magazine, does not (A/A: docs/perf/v2-ab-check.md).
    // Both sides run the same allocator, so the comparison stays fair.
    command
        .env("MallocNanoZone", "0")
        .env("MallocMaxMagazines", "1")
        .arg("run");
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
