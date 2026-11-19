//! The paired comparison: per workload, base against head, round by round.
//!
//! Each round runs base and then head (or head and then base: the driver
//! alternates the order) back to back, so the two readings of a round share
//! the machine's state. The figure compared is the round's ratio
//! head / base of frame-thread instructions per frame; the change is the
//! median ratio minus one, and the spread is the range of the ratios across
//! rounds. Nothing is stored between comparisons.
//!
//! A gating workload fails on any of four rules (`Limits`):
//! - instructions: the change is above the limit;
//! - off-thread work: head's process count minus its frame-thread count
//!   grew, per frame, by more than the limit times base's frame-thread
//!   count, so work moved off the frame thread cannot read as a speed-up;
//! - allocations: head allocates more per frame than base by more than an
//!   absolute number (the counts repeat exactly);
//! - bytes: head allocates more bytes per frame than base by more than an
//!   absolute number.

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
    /// Reported and never gating: the workload's counts are not repeatable
    /// (the tool's advisory list says why: `list` prints it).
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

    fn thread_per_frame(&self) -> f64 {
        self.per_frame(self.thread_instructions)
    }

    /// Instructions per frame outside the frame thread (process minus
    /// thread; slightly negative when nothing else runs, because the two
    /// counters are read a few hundred instructions apart).
    fn off_thread_per_frame(&self) -> f64 {
        (self.process_instructions as f64 - self.thread_instructions as f64)
            / self.frames.max(1) as f64
    }
}

/// The gate's limits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Fraction of base's frame-thread instructions per frame (0.01 is 1 %)
    /// for the instruction rule and the off-thread rule.
    pub instructions: f64,
    /// Allocations per frame head may add.
    pub allocs_per_frame: f64,
    /// Bytes allocated per frame head may add.
    pub bytes_per_frame: f64,
}

/// One round: every workload once on each side.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub base: Vec<WorkloadRun>,
    pub head: Vec<WorkloadRun>,
}

/// Which rules a workload broke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub instructions: bool,
    pub off_thread: bool,
    pub allocations: bool,
    pub bytes: bool,
}

impl Verdict {
    pub const fn fails(self) -> bool {
        self.instructions || self.off_thread || self.allocations || self.bytes
    }

    pub fn label(self) -> String {
        if !self.fails() {
            return "ok".to_owned();
        }
        let rules: Vec<&str> = [
            (self.instructions, "instructions"),
            (self.off_thread, "off-thread"),
            (self.allocations, "allocations"),
            (self.bytes, "bytes"),
        ]
        .into_iter()
        .filter_map(|(broken, name)| broken.then_some(name))
        .collect();
        format!("FAIL {}", rules.join("+"))
    }
}

/// One workload's comparison over every round.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub workload: String,
    pub frames: u64,
    /// Median frame-thread instructions per frame over the rounds.
    pub base_instructions: f64,
    pub head_instructions: f64,
    /// The per-round ratios head / base, in round order.
    pub ratios: Vec<f64>,
    /// Median ratio minus one.
    pub change: f64,
    /// Largest ratio minus smallest.
    pub spread: f64,
    /// Median off-thread instructions per frame.
    pub base_off_thread: f64,
    pub head_off_thread: f64,
    /// Head's off-thread growth per frame, as a fraction of base's
    /// frame-thread instructions per frame.
    pub off_thread_change: f64,
    pub base_allocs: f64,
    pub head_allocs: f64,
    pub base_alloc_bytes: f64,
    pub head_alloc_bytes: f64,
    /// Published frames (the same in every round of a gating workload).
    pub base_published: u64,
    pub head_published: u64,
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

/// Why two sides cannot be compared. `Frames`, `Published` and `Missing`
/// mean the workloads differ between the sides (a person decides); `Zero`
/// and `NoRounds` mean the measurement itself failed.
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
    /// A gating workload's loop published a different number of frames on
    /// the two sides: head changes what the loop does, not only its cost.
    Published {
        round: usize,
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

impl Mismatch {
    /// Whether this is a difference between the workloads (a person looks
    /// at it), not a broken measurement.
    pub const fn needs_a_person(&self) -> bool {
        matches!(
            self,
            Self::Missing { .. } | Self::Frames { .. } | Self::Published { .. }
        )
    }
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoRounds => write!(f, "no rounds ran"),
            Self::Missing { round, workload } => write!(
                f,
                "round {round}: workload `{workload}` ran on one side only: the workload set \
                 differs between the commits"
            ),
            Self::Frames {
                workload,
                base,
                head,
            } => write!(
                f,
                "workload `{workload}` measures {base} frames on base and {head} on head: \
                 the workload differs between the commits"
            ),
            Self::Published {
                round,
                workload,
                base,
                head,
            } => write!(
                f,
                "round {round}: workload `{workload}` published {base} frames on base and \
                 {head} on head: head changes how many frames the loop produces, so its cost \
                 per frame is not comparable"
            ),
            Self::Zero { round, workload } => write!(
                f,
                "round {round}: workload `{workload}` read zero instructions"
            ),
        }
    }
}

/// Compare every workload over `rounds`, in the order base's first round
/// lists them.
pub fn compare(rounds: &[Round], limits: Limits) -> Result<Vec<Row>, Mismatch> {
    let first = rounds.first().ok_or(Mismatch::NoRounds)?;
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
            let advisory = base.advisory || head.advisory;
            if !advisory && base.published != head.published {
                return Err(Mismatch::Published {
                    round: index,
                    workload: name.to_owned(),
                    base: base.published,
                    head: head.published,
                });
            }
            if base.thread_instructions == 0 || head.thread_instructions == 0 {
                return Err(Mismatch::Zero {
                    round: index,
                    workload: name.to_owned(),
                });
            }
            pairs.push((base, head));
        }
        rows.push(row(name, &pairs, limits));
    }
    Ok(rows)
}

fn row(name: &str, pairs: &[(WorkloadRun, WorkloadRun)], limits: Limits) -> Row {
    let ratios: Vec<f64> = pairs
        .iter()
        .map(|(base, head)| head.thread_per_frame() / base.thread_per_frame())
        .collect();
    let base_median = |value: &dyn Fn(&WorkloadRun) -> f64| {
        median(
            &pairs
                .iter()
                .map(|(base, _)| value(base))
                .collect::<Vec<_>>(),
        )
    };
    let head_median = |value: &dyn Fn(&WorkloadRun) -> f64| {
        median(
            &pairs
                .iter()
                .map(|(_, head)| value(head))
                .collect::<Vec<_>>(),
        )
    };
    let allocs = |run: &WorkloadRun| run.per_frame(run.allocs);
    let bytes = |run: &WorkloadRun| run.per_frame(run.alloc_bytes);
    let wall = |run: &WorkloadRun| run.per_frame(run.wall_ns);
    let published = |run: &WorkloadRun| run.published as f64;
    let change = median(&ratios) - 1.0;
    let spread = ratios.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - ratios.iter().copied().fold(f64::INFINITY, f64::min);
    let base_instructions = base_median(&WorkloadRun::thread_per_frame);
    let base_off_thread = base_median(&WorkloadRun::off_thread_per_frame);
    let head_off_thread = head_median(&WorkloadRun::off_thread_per_frame);
    let off_thread_change = (head_off_thread - base_off_thread) / base_instructions;
    let base_allocs = base_median(&allocs);
    let head_allocs = head_median(&allocs);
    let base_alloc_bytes = base_median(&bytes);
    let head_alloc_bytes = head_median(&bytes);
    let verdict = Verdict {
        instructions: change > limits.instructions,
        off_thread: off_thread_change > limits.instructions,
        allocations: head_allocs - base_allocs > limits.allocs_per_frame,
        bytes: head_alloc_bytes - base_alloc_bytes > limits.bytes_per_frame,
    };
    let min = |values: Vec<f64>| values.into_iter().fold(f64::INFINITY, f64::min);
    Row {
        workload: name.to_owned(),
        frames: pairs[0].0.frames,
        base_instructions,
        head_instructions: head_median(&WorkloadRun::thread_per_frame),
        ratios,
        change,
        spread,
        base_off_thread,
        head_off_thread,
        off_thread_change,
        base_allocs,
        head_allocs,
        base_alloc_bytes,
        head_alloc_bytes,
        base_published: base_median(&published) as u64,
        head_published: head_median(&published) as u64,
        base_wall_min: min(pairs.iter().map(|(base, _)| wall(base)).collect()),
        head_wall_min: min(pairs.iter().map(|(_, head)| wall(head)).collect()),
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

fn verdict_cell(row: &Row) -> String {
    if row.gates {
        row.verdict.label()
    } else {
        format!("advisory ({})", row.verdict.label())
    }
}

/// The report: one line per workload, then the failing workloads by name.
pub fn report(rows: &[Row], limits: Limits, rounds: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "kui-ab: {rounds} rounds; limits: frame-thread instructions +{:.2} %, off-thread \
         growth +{:.2} % of base's frame thread, allocations +{} per frame, bytes +{} per frame",
        limits.instructions * 100.0,
        limits.instructions * 100.0,
        limits.allocs_per_frame,
        limits.bytes_per_frame,
    );
    let _ = writeln!(
        out,
        "{:<22} {:>6} {:>11} {:>14} {:>14} {:>9} {:>8} {:>9} {:>19} {:>23} {:>19}  verdict",
        "workload",
        "frames",
        "pub b>h",
        "base instr/f",
        "head instr/f",
        "change",
        "spread",
        "off-thr",
        "allocs/f base>head",
        "bytes/f base>head",
        "wall min/f us b>h",
    );
    for row in rows {
        let _ = writeln!(
            out,
            "{:<22} {:>6} {:>11} {:>14.0} {:>14.0} {:>+8.3}% {:>7.3}% {:>+8.3}% {:>19} {:>23} \
             {:>19}  {}",
            row.workload,
            row.frames,
            format!("{}>{}", row.base_published, row.head_published),
            row.base_instructions,
            row.head_instructions,
            row.change * 100.0,
            row.spread * 100.0,
            row.off_thread_change * 100.0,
            format!("{:.1}>{:.1}", row.base_allocs, row.head_allocs),
            format!("{:.0}>{:.0}", row.base_alloc_bytes, row.head_alloc_bytes),
            format!(
                "{:.1}>{:.1}",
                row.base_wall_min / 1_000.0,
                row.head_wall_min / 1_000.0
            ),
            verdict_cell(row),
        );
    }
    let failing = failing(rows);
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

/// The gating workloads that fail, in report order.
pub fn failing(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.fails())
        .map(|row| row.workload.clone())
        .collect()
}

/// One history line per workload: `context` (when, which commits, which
/// attempt) then the row's figures and verdict, space-separated `key=value`.
pub fn log_lines(rows: &[Row], context: &str) -> String {
    let mut out = String::new();
    for row in rows {
        let _ = writeln!(
            out,
            "{context} workload={} frames={} published={}>{} base_instr={:.0} head_instr={:.0} \
             change={:+.3}% spread={:.3}% off_thread={:+.3}% allocs={:.2}>{:.2} \
             bytes={:.0}>{:.0} gates={} verdict={}",
            row.workload,
            row.frames,
            row.base_published,
            row.head_published,
            row.base_instructions,
            row.head_instructions,
            row.change * 100.0,
            row.spread * 100.0,
            row.off_thread_change * 100.0,
            row.base_allocs,
            row.head_allocs,
            row.base_alloc_bytes,
            row.head_alloc_bytes,
            row.gates,
            row.verdict.label().replace(' ', "-"),
        );
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const LIMITS: Limits = Limits {
        instructions: 0.01,
        allocs_per_frame: 0.5,
        bytes_per_frame: 64.0,
    };

    /// A run of 100 frames: `instructions` on the frame thread, as many
    /// again plus nothing elsewhere, `allocs` allocations of 16 bytes.
    pub fn run(workload: &str, instructions: u64, allocs: u64) -> WorkloadRun {
        WorkloadRun {
            workload: workload.to_owned(),
            frames: 100,
            published: 100,
            advisory: false,
            process_instructions: instructions,
            thread_instructions: instructions,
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
        assert_eq!(rows[0].verdict, Verdict::default());
        assert!(!rows[0].fails());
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
        assert!(rows[0].verdict.instructions && rows[0].fails());
    }

    #[test]
    fn a_change_equal_to_the_limit_passes_and_one_above_it_fails() {
        // 1.25 % sits exactly on a 1.25 % limit (both exact in binary).
        let limits = Limits {
            instructions: 0.0125,
            ..LIMITS
        };
        let at = vec![round(&[(1_000_000, 50)], &[(1_012_500, 50)]); 3];
        assert!(!compare(&at, limits).unwrap()[0].fails());
        let above = vec![round(&[(1_000_000, 50)], &[(1_012_600, 50)]); 3];
        assert!(compare(&above, limits).unwrap()[0].verdict.instructions);
    }

    #[test]
    fn a_faster_head_passes() {
        let rounds = vec![round(&[(1_000_000, 50)], &[(500_000, 20)]); 3];
        let rows = compare(&rounds, LIMITS).unwrap();
        assert!((rows[0].change + 0.5).abs() < 1e-12);
        assert!(!rows[0].fails());
    }

    #[test]
    fn work_moved_off_the_frame_thread_fails() {
        // Head halves the frame thread and moves the half to another
        // thread: the process total is unchanged.
        let mut r = round(&[(1_000_000, 50)], &[(1_000_000, 50)]);
        r.head[0].thread_instructions = 500_000;
        let rows = compare(&vec![r.clone(); 3], LIMITS).unwrap();
        assert!(rows[0].change < 0.0, "the frame thread reads faster");
        assert!((rows[0].off_thread_change - 0.5).abs() < 1e-12);
        assert_eq!(
            rows[0].verdict,
            Verdict {
                off_thread: true,
                ..Verdict::default()
            }
        );
        assert!(rows[0].fails());
        // Off-thread work that does not grow, or grows within the limit
        // (0.5 % of base's frame thread), passes.
        let mut both = r;
        both.base[0].process_instructions = 1_500_000;
        both.head[0].process_instructions = 1_005_000;
        both.head[0].thread_instructions = 1_000_000;
        assert!(!compare(&vec![both; 3], LIMITS).unwrap()[0].fails());
    }

    #[test]
    fn the_allocation_limit_is_absolute_per_frame() {
        // 100 frames: 50 more allocations is +0.5 per frame, on the limit.
        let on = vec![round(&[(1_000_000, 100_000)], &[(1_000_000, 100_050)]); 3];
        let rows = compare(&on, LIMITS).unwrap();
        assert!(!rows[0].verdict.allocations, "{rows:?}");
        // One more is above it, however large the per-frame count: 0.05 %.
        let above = vec![round(&[(1_000_000, 100_000)], &[(1_000_000, 100_051)]); 3];
        let rows = compare(&above, LIMITS).unwrap();
        assert!(rows[0].verdict.allocations && rows[0].fails());
    }

    #[test]
    fn the_byte_limit_is_absolute_per_frame() {
        let mut r = round(&[(1_000_000, 50)], &[(1_000_000, 50)]);
        r.head[0].alloc_bytes += 6_400;
        assert!(!compare(&vec![r.clone(); 3], LIMITS).unwrap()[0].fails());
        r.head[0].alloc_bytes += 1;
        let rows = compare(&vec![r; 3], LIMITS).unwrap();
        assert_eq!(rows[0].verdict.label(), "FAIL bytes");
    }

    #[test]
    fn the_label_names_every_broken_rule() {
        // +9.5 allocations and +152 bytes per frame.
        let both = vec![round(&[(1_000_000, 50)], &[(2_000_000, 1_000)]); 3];
        let rows = compare(&both, LIMITS).unwrap();
        assert_eq!(
            rows[0].verdict.label(),
            "FAIL instructions+allocations+bytes"
        );
    }

    #[test]
    fn workloads_that_differ_between_the_sides_need_a_person() {
        assert_eq!(compare(&[], LIMITS), Err(Mismatch::NoRounds));
        let mut frames = round(&[(1, 1)], &[(1, 1)]);
        frames.head[0].frames = 99;
        let error = compare(&[frames], LIMITS).unwrap_err();
        assert!(matches!(
            error,
            Mismatch::Frames {
                base: 100,
                head: 99,
                ..
            }
        ));
        assert!(error.needs_a_person());
        let missing = round(&[(1, 1), (1, 1)], &[(1, 1)]);
        assert!(matches!(
            compare(&[missing], LIMITS),
            Err(Mismatch::Missing { workload, .. }) if workload == "w1"
        ));
        let extra = round(&[(1, 1)], &[(1, 1), (1, 1)]);
        let error = compare(&[extra], LIMITS).unwrap_err();
        assert!(matches!(&error, Mismatch::Missing { workload, .. } if workload == "w1"));
        assert!(error.needs_a_person());
        let zero = round(&[(0, 1)], &[(1, 1)]);
        let error = compare(&[zero], LIMITS).unwrap_err();
        assert!(matches!(error, Mismatch::Zero { .. }));
        assert!(!error.needs_a_person());
    }

    #[test]
    fn a_published_frame_count_that_differs_needs_a_person_unless_advisory() {
        let mut r = round(&[(1_000, 1)], &[(1_000, 1)]);
        r.head[0].published = 99;
        let error = compare(&[r.clone()], LIMITS).unwrap_err();
        assert!(matches!(
            error,
            Mismatch::Published {
                base: 100,
                head: 99,
                ..
            }
        ));
        assert!(error.needs_a_person());
        r.head[0].advisory = true;
        let rows = compare(&[r], LIMITS).unwrap();
        assert_eq!((rows[0].base_published, rows[0].head_published), (100, 99));
    }

    #[test]
    fn an_advisory_workload_is_reported_and_never_fails() {
        let mut r = round(&[(1_000_000, 50)], &[(2_000_000, 1_000)]);
        r.head[0].advisory = true;
        let rows = compare(&vec![r; 3], LIMITS).unwrap();
        assert!(rows[0].verdict.fails());
        assert!(!rows[0].gates && !rows[0].fails());
        let text = report(&rows, LIMITS, 3);
        assert!(
            text.contains("advisory (FAIL instructions+allocations+bytes)"),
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
        assert!(text.contains("100>100"), "published per side: {text}");
        assert_eq!(failing(&rows), vec!["w1".to_owned()]);
        let pass = report(&rows[..1], LIMITS, 3);
        assert!(pass.contains("result: pass (1 workloads)"), "{pass}");
        assert!(pass.lines().nth(2).unwrap().starts_with("w0 "), "{pass}");
    }

    #[test]
    fn the_log_has_one_line_per_workload_with_its_context() {
        let rounds = vec![
            round(
                &[(1_000_000, 50), (1_000_000, 50)],
                &[(1_000_000, 50), (1_100_000, 50)]
            );
            2
        ];
        let rows = compare(&rounds, LIMITS).unwrap();
        let log = log_lines(&rows, "t=1 base=aa head=bb attempt=1");
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("t=1 base=aa head=bb attempt=1 workload=w0 "));
        assert!(
            lines[1].ends_with("verdict=FAIL-instructions"),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains("change=+10.000%"), "{}", lines[1]);
    }
}
