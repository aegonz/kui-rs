//! The paired comparison: per workload, base against head, round by round.
//!
//! Each round runs base and then head (or head and then base: the driver
//! alternates the order) back to back, so the two readings of a round share
//! the machine's state. The figure compared is the round's ratio
//! head / base of instructions per frame; the change is the median ratio
//! minus one, and the spread is the range of the ratios across rounds.
//! A workload fails when its change is above the threshold. Nothing is
//! stored between comparisons.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// One workload's totals over its measured frames, from one process.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadRun {
    pub workload: String,
    /// Scripted frames measured (the workload's own count; a frame that
    /// produced nothing still counts).
    pub frames: u64,
    /// Frames the loop published over them (a clean slot publishes none).
    #[serde(default)]
    pub published: u64,
    /// Reported and never gating: the workload's instruction count is not
    /// repeatable (`workloads::ADVISORY` says why).
    #[serde(default)]
    pub advisory: bool,
    pub process_instructions: u64,
    pub thread_instructions: u64,
    pub process_cycles: u64,
    pub thread_cycles: u64,
    /// Allocations and bytes allocated by the whole process.
    pub allocs: u64,
    pub alloc_bytes: u64,
    pub wall_ns: u64,
}

impl WorkloadRun {
    fn per_frame(&self, total: u64) -> f64 {
        total as f64 / self.frames.max(1) as f64
    }
}

/// Which instruction count a comparison gates on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Scope {
    /// Every thread of the process (`proc_pid_rusage`).
    Process,
    /// The thread that runs the frame loop (`thread_selfcounts`).
    Thread,
}

impl Scope {
    fn instructions(self, run: &WorkloadRun) -> u64 {
        match self {
            Self::Process => run.process_instructions,
            Self::Thread => run.thread_instructions,
        }
    }
}

/// The gate's limits, as fractions (0.01 is 1 %).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// A workload fails when its median instructions ratio is above
    /// `1 + instructions`.
    pub instructions: f64,
    /// A workload fails when head's median allocations per frame are above
    /// base's by more than this fraction.
    pub allocations: f64,
    pub scope: Scope,
}

/// One round: every workload once on each side.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub base: Vec<WorkloadRun>,
    pub head: Vec<WorkloadRun>,
}

/// The verdict on one workload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// Instructions per frame rose above the limit.
    Instructions,
    /// Allocations per frame rose above the limit.
    Allocations,
    /// Both rose above their limits.
    Both,
}

impl Verdict {
    const fn label(self) -> &'static str {
        match self {
            Self::Pass => "ok",
            Self::Instructions => "FAIL instructions",
            Self::Allocations => "FAIL allocations",
            Self::Both => "FAIL instructions+allocations",
        }
    }

    pub const fn fails(self) -> bool {
        !matches!(self, Self::Pass)
    }
}

/// One workload's comparison over every round.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub workload: String,
    pub frames: u64,
    /// Median instructions per frame over the rounds.
    pub base_instructions: f64,
    pub head_instructions: f64,
    /// The per-round ratios head / base, in round order.
    pub ratios: Vec<f64>,
    /// Median ratio minus one.
    pub change: f64,
    /// Largest ratio minus smallest.
    pub spread: f64,
    pub base_allocs: f64,
    pub head_allocs: f64,
    pub base_alloc_bytes: f64,
    pub head_alloc_bytes: f64,
    /// Minimum wall time per frame over the rounds, in nanoseconds
    /// (reported, never compared).
    pub base_wall_min: f64,
    pub head_wall_min: f64,
    pub verdict: Verdict,
    /// Whether the verdict can fail the comparison (false for an advisory
    /// workload).
    pub gates: bool,
}

impl Row {
    /// Whether this row fails the comparison.
    pub const fn fails(&self) -> bool {
        self.gates && self.verdict.fails()
    }
}

/// Why two sides cannot be compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mismatch {
    NoRounds,
    /// A workload ran on one side of a round and not on the other.
    Missing {
        round: usize,
        workload: String,
    },
    /// The two sides measured a different number of frames: the workload
    /// itself differs between the commits.
    Frames {
        workload: String,
        base: u64,
        head: u64,
    },
    /// A side read zero instructions, so no ratio exists.
    Zero {
        round: usize,
        workload: String,
    },
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoRounds => write!(f, "no rounds ran"),
            Self::Missing { round, workload } => {
                write!(
                    f,
                    "round {round}: workload `{workload}` ran on one side only"
                )
            }
            Self::Frames {
                workload,
                base,
                head,
            } => write!(
                f,
                "workload `{workload}` measures {base} frames on base and {head} on head: \
                 the workload differs between the commits"
            ),
            Self::Zero { round, workload } => {
                write!(
                    f,
                    "round {round}: workload `{workload}` read zero instructions"
                )
            }
        }
    }
}

/// Compare every workload over `rounds`, in the order base's first round
/// lists them.
pub fn compare(rounds: &[Round], limits: Limits) -> Result<Vec<Row>, Mismatch> {
    let first = rounds.first().ok_or(Mismatch::NoRounds)?;
    let mut rows = Vec::with_capacity(first.base.len());
    for name in first.base.iter().map(|run| run.workload.as_str()) {
        let mut pairs = Vec::with_capacity(rounds.len());
        for (index, round) in rounds.iter().enumerate() {
            let find = |side: &[WorkloadRun]| side.iter().find(|run| run.workload == name).cloned();
            let (Some(base), Some(head)) = (find(&round.base), find(&round.head)) else {
                return Err(Mismatch::Missing {
                    round: index,
                    workload: name.to_owned(),
                });
            };
            if base.frames != head.frames {
                return Err(Mismatch::Frames {
                    workload: name.to_owned(),
                    base: base.frames,
                    head: head.frames,
                });
            }
            if limits.scope.instructions(&base) == 0 || limits.scope.instructions(&head) == 0 {
                return Err(Mismatch::Zero {
                    round: index,
                    workload: name.to_owned(),
                });
            }
            pairs.push((base, head));
        }
        rows.push(row(name, &pairs, limits));
    }
    // A workload only head runs is new in head: nothing to compare it with.
    for (index, round) in rounds.iter().enumerate() {
        let extra = round
            .head
            .iter()
            .find(|run| !round.base.iter().any(|b| b.workload == run.workload));
        if let Some(run) = extra {
            return Err(Mismatch::Missing {
                round: index,
                workload: run.workload.clone(),
            });
        }
    }
    Ok(rows)
}

fn row(name: &str, pairs: &[(WorkloadRun, WorkloadRun)], limits: Limits) -> Row {
    let instructions = |run: &WorkloadRun| run.per_frame(limits.scope.instructions(run));
    let ratios: Vec<f64> = pairs
        .iter()
        .map(|(base, head)| instructions(head) / instructions(base))
        .collect();
    let median_of = |side: fn(&(WorkloadRun, WorkloadRun)) -> &WorkloadRun,
                     value: &dyn Fn(&WorkloadRun) -> f64| {
        median(
            &pairs
                .iter()
                .map(|pair| value(side(pair)))
                .collect::<Vec<_>>(),
        )
    };
    fn base(pair: &(WorkloadRun, WorkloadRun)) -> &WorkloadRun {
        &pair.0
    }
    fn head(pair: &(WorkloadRun, WorkloadRun)) -> &WorkloadRun {
        &pair.1
    }
    let allocs = |run: &WorkloadRun| run.per_frame(run.allocs);
    let bytes = |run: &WorkloadRun| run.per_frame(run.alloc_bytes);
    let wall_min = |side: fn(&(WorkloadRun, WorkloadRun)) -> &WorkloadRun| {
        pairs
            .iter()
            .map(|pair| side(pair).per_frame(side(pair).wall_ns))
            .fold(f64::INFINITY, f64::min)
    };
    let change = median(&ratios) - 1.0;
    let spread = ratios.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - ratios.iter().copied().fold(f64::INFINITY, f64::min);
    let base_allocs = median_of(base, &allocs);
    let head_allocs = median_of(head, &allocs);
    let instructions_fail = change > limits.instructions;
    let allocations_fail = head_allocs > base_allocs * (1.0 + limits.allocations);
    let verdict = match (instructions_fail, allocations_fail) {
        (false, false) => Verdict::Pass,
        (true, false) => Verdict::Instructions,
        (false, true) => Verdict::Allocations,
        (true, true) => Verdict::Both,
    };
    Row {
        workload: name.to_owned(),
        frames: pairs[0].0.frames,
        base_instructions: median_of(base, &instructions),
        head_instructions: median_of(head, &instructions),
        ratios,
        change,
        spread,
        base_allocs,
        head_allocs,
        base_alloc_bytes: median_of(base, &bytes),
        head_alloc_bytes: median_of(head, &bytes),
        base_wall_min: wall_min(base),
        head_wall_min: wall_min(head),
        verdict,
        gates: !pairs
            .iter()
            .any(|(base, head)| base.advisory || head.advisory),
    }
}

/// The median; the mean of the middle two for an even count.
pub fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    match n {
        0 => f64::NAN,
        _ if n % 2 == 1 => sorted[n / 2],
        _ => (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0,
    }
}

/// The report: one line per workload, then the failing workloads by name.
pub fn report(rows: &[Row], limits: Limits, rounds: usize) -> String {
    let mut out = String::new();
    let scope = match limits.scope {
        Scope::Process => "process",
        Scope::Thread => "thread",
    };
    let _ = writeln!(
        out,
        "kui-ab: {rounds} rounds, instructions per frame ({scope} scope), limit +{:.2} %, \
         allocations limit +{:.2} %",
        limits.instructions * 100.0,
        limits.allocations * 100.0,
    );
    let _ = writeln!(
        out,
        "{:<22} {:>6} {:>14} {:>14} {:>9} {:>8} {:>21} {:>19}  verdict",
        "workload",
        "frames",
        "base instr/f",
        "head instr/f",
        "change",
        "spread",
        "allocs/f base>head",
        "wall min/f us b>h",
    );
    for row in rows {
        let _ = writeln!(
            out,
            "{:<22} {:>6} {:>14.0} {:>14.0} {:>+8.3}% {:>7.3}% {:>21} {:>19}  {}",
            row.workload,
            row.frames,
            row.base_instructions,
            row.head_instructions,
            row.change * 100.0,
            row.spread * 100.0,
            format!("{:.1}>{:.1}", row.base_allocs, row.head_allocs),
            format!(
                "{:.1}>{:.1}",
                row.base_wall_min / 1_000.0,
                row.head_wall_min / 1_000.0
            ),
            if row.gates {
                row.verdict.label().to_owned()
            } else {
                format!("advisory ({})", row.verdict.label())
            },
        );
    }
    let failing: Vec<&str> = rows
        .iter()
        .filter(|row| row.fails())
        .map(|row| row.workload.as_str())
        .collect();
    if failing.is_empty() {
        let _ = writeln!(out, "result: pass ({} workloads)", rows.len());
    } else {
        let _ = writeln!(
            out,
            "result: FAIL ({} of {} workloads): {}",
            failing.len(),
            rows.len(),
            failing.join(", ")
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        instructions: 0.01,
        allocations: 0.0,
        scope: Scope::Process,
    };

    fn run(workload: &str, instructions: u64, allocs: u64) -> WorkloadRun {
        WorkloadRun {
            workload: workload.to_owned(),
            frames: 100,
            published: 100,
            advisory: false,
            process_instructions: instructions,
            thread_instructions: instructions / 2,
            process_cycles: 1,
            thread_cycles: 1,
            allocs,
            alloc_bytes: allocs * 16,
            wall_ns: 1_000_000,
        }
    }

    fn round(base: &[(u64, u64)], head: &[(u64, u64)]) -> Round {
        let side = |runs: &[(u64, u64)]| {
            runs.iter()
                .enumerate()
                .map(|(i, &(instr, allocs))| run(&format!("w{i}"), instr, allocs))
                .collect()
        };
        Round {
            base: side(base),
            head: side(head),
        }
    }

    #[test]
    fn the_median_takes_the_middle_value() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert!(median(&[]).is_nan());
    }

    #[test]
    fn equal_sides_pass_with_no_change() {
        let rounds = vec![round(&[(1_000_000, 50)], &[(1_000_000, 50)]); 3];
        let rows = compare(&rounds, LIMITS).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].change, 0.0);
        assert_eq!(rows[0].spread, 0.0);
        assert_eq!(rows[0].base_instructions, 10_000.0);
        assert_eq!(rows[0].verdict, Verdict::Pass);
    }

    #[test]
    fn the_change_is_the_median_of_the_paired_ratios() {
        // Round ratios 1.02, 1.00 and 1.05: the median is 1.02, and the
        // outlier round does not move it.
        let rounds = vec![
            round(&[(1_000_000, 50)], &[(1_020_000, 50)]),
            round(&[(1_100_000, 50)], &[(1_100_000, 50)]),
            round(&[(1_000_000, 50)], &[(1_050_000, 50)]),
        ];
        let rows = compare(&rounds, LIMITS).unwrap();
        assert!((rows[0].change - 0.02).abs() < 1e-12, "{rows:?}");
        assert!((rows[0].spread - 0.05).abs() < 1e-12);
        assert_eq!(rows[0].verdict, Verdict::Instructions);
    }

    #[test]
    fn a_change_at_the_limit_passes_and_above_it_fails() {
        let at = vec![round(&[(1_000_000, 50)], &[(1_010_000, 50)]); 3];
        let limits = Limits {
            instructions: 0.010_000_1,
            ..LIMITS
        };
        assert_eq!(compare(&at, limits).unwrap()[0].verdict, Verdict::Pass);
        let above = vec![round(&[(1_000_000, 50)], &[(1_010_100, 50)]); 3];
        assert_eq!(
            compare(&above, LIMITS).unwrap()[0].verdict,
            Verdict::Instructions
        );
    }

    #[test]
    fn a_faster_head_passes() {
        let rounds = vec![round(&[(1_000_000, 50)], &[(500_000, 20)]); 3];
        let rows = compare(&rounds, LIMITS).unwrap();
        assert!((rows[0].change + 0.5).abs() < 1e-12);
        assert_eq!(rows[0].verdict, Verdict::Pass);
    }

    #[test]
    fn more_allocations_fail_on_their_own_limit() {
        let rounds = vec![round(&[(1_000_000, 50)], &[(1_000_000, 51)]); 3];
        let rows = compare(&rounds, LIMITS).unwrap();
        assert_eq!(rows[0].verdict, Verdict::Allocations);
        let loose = Limits {
            allocations: 0.05,
            ..LIMITS
        };
        assert_eq!(compare(&rounds, loose).unwrap()[0].verdict, Verdict::Pass);
        let both = vec![round(&[(1_000_000, 50)], &[(2_000_000, 60)]); 3];
        assert_eq!(compare(&both, LIMITS).unwrap()[0].verdict, Verdict::Both);
    }

    #[test]
    fn the_scope_picks_the_instruction_count() {
        // Process doubles, thread does not move.
        let mut r = round(&[(1_000_000, 50)], &[(2_000_000, 50)]);
        r.head[0].thread_instructions = 500_000;
        let rounds = vec![r; 3];
        let process = compare(&rounds, LIMITS).unwrap();
        assert_eq!(process[0].verdict, Verdict::Instructions);
        let thread = compare(
            &rounds,
            Limits {
                scope: Scope::Thread,
                ..LIMITS
            },
        )
        .unwrap();
        assert_eq!(thread[0].change, 0.0);
        assert_eq!(thread[0].verdict, Verdict::Pass);
    }

    #[test]
    fn workloads_that_differ_between_the_sides_cannot_be_compared() {
        assert_eq!(compare(&[], LIMITS), Err(Mismatch::NoRounds));
        let mut frames = round(&[(1, 1)], &[(1, 1)]);
        frames.head[0].frames = 99;
        assert!(matches!(
            compare(&[frames], LIMITS),
            Err(Mismatch::Frames {
                base: 100,
                head: 99,
                ..
            })
        ));
        let missing = round(&[(1, 1), (1, 1)], &[(1, 1)]);
        assert!(matches!(
            compare(&[missing], LIMITS),
            Err(Mismatch::Missing { workload, .. }) if workload == "w1"
        ));
        let extra = round(&[(1, 1)], &[(1, 1), (1, 1)]);
        assert!(matches!(
            compare(&[extra], LIMITS),
            Err(Mismatch::Missing { workload, .. }) if workload == "w1"
        ));
        let zero = round(&[(0, 1)], &[(1, 1)]);
        assert!(matches!(
            compare(&[zero], LIMITS),
            Err(Mismatch::Zero { .. })
        ));
    }

    #[test]
    fn an_advisory_workload_is_reported_and_never_fails() {
        let mut r = round(&[(1_000_000, 50)], &[(2_000_000, 80)]);
        r.head[0].advisory = true;
        let rows = compare(&vec![r; 3], LIMITS).unwrap();
        assert_eq!(rows[0].verdict, Verdict::Both);
        assert!(!rows[0].gates && !rows[0].fails());
        let text = report(&rows, LIMITS, 3);
        assert!(
            text.contains("advisory (FAIL instructions+allocations)"),
            "{text}"
        );
        assert!(text.contains("result: pass"), "{text}");
    }

    #[test]
    fn the_report_names_each_failing_workload() {
        let rounds = vec![
            round(
                &[(1_000_000, 50), (1_000_000, 50)],
                &[(1_000_000, 50), (1_100_000, 50)]
            );
            3
        ];
        let rows = compare(&rounds, LIMITS).unwrap();
        let text = report(&rows, LIMITS, 3);
        assert!(
            text.contains("result: FAIL (1 of 2 workloads): w1"),
            "{text}"
        );
        assert!(text.contains("+10.000%"), "{text}");
        let pass = report(&rows[..1], LIMITS, 3);
        assert!(pass.contains("result: pass (1 workloads)"), "{pass}");
        assert!(pass.lines().nth(2).unwrap().starts_with("w0 "), "{pass}");
    }
}
