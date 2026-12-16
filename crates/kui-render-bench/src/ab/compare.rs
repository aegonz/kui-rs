//! The paired comparison: per workload, base against head, round by round.
//!
//! Each round runs base and then head (or head and then base: the driver
//! alternates the order) back to back, so the two readings of a round share
//! the machine's state. The figure compared is the round's ratio
//! head / base of frame-thread instructions per frame; the change is the
//! median ratio minus one, and the spread is the range of the ratios across
//! rounds. Nothing is stored between comparisons.
//!
//! A gating workload fails on any of five rules (`Limits`, [`Rule`]):
//! - instructions: the change is above the limit;
//! - off-thread work: head's process count minus its frame-thread count
//!   grew, per frame, by more than the limit times base's frame-thread
//!   count, so work moved off the frame thread cannot read as a speed-up;
//! - allocations: head allocates more per frame than base by more than an
//!   absolute number (the counts repeat exactly);
//! - bytes: head allocates more bytes per frame than base by more than an
//!   absolute number;
//! - ceiling: head's lowest frame-thread instructions per frame over the
//!   rounds is above the workload's own budget ([`Ceiling`]), whatever base
//!   reads: a design bar that small costs, each within the instruction
//!   limit, cannot wear down. Only the workloads listed have one.
//!
//! The renderer's rows (`render/`, [`judged_by_floor`]) are read two more
//! ways (F-192 Parts B and C; the A/B check notes, "The floor"):
//! - their instruction rule also reads the floor: each side's lowest
//!   frame-thread instructions per frame over the rounds. Noise on a loaded
//!   machine mostly adds instructions, so the lowest reading is the one
//!   nearest the work, and head's floor over base's, minus one, is the floor
//!   change. A floor is trusted only when the side's two lowest readings
//!   agree within `Limits::replicate`. Over the pooled rounds the floor is
//!   each side's lower quartile instead (`Limits::pooled_floor_quantile`,
//!   F-484), trusted when that reading and the next agree within the same
//!   share: some rows' counts also dip under load (probably a cheaper path
//!   the frame takes when the GPU keeps up, F-485), and one side's few dips
//!   would otherwise be read as a cost or a gain. Which test the rule
//!   applies depends on the comparison ([`Stage`]).
//! - their off-thread rule reads each process over its whole measured span,
//!   every frame and the waits for the GPU between them (where Metal's
//!   threads do their work), less the frame thread over the same span, and
//!   pairs the sides by round: the growth is the median over rounds of head
//!   minus base, against the instruction limit. Comparison 1 only flags a
//!   row whose growth is above the limit; the pooled rounds judge it by a
//!   one-sided sign test ([`Stage::PooledOffThread`], F-445): it fails only
//!   when so many of the rounds read a growth above the limit that a head
//!   whose median growth in a round is no more than the limit would do so
//!   with a chance of at most `Limits::off_thread_alpha` (each round above it
//!   with a chance of at most a half, the rounds independent given their
//!   order). The count needs no model of the rounds' noise, so the bar
//!   carries no allowance for it. Metal's threads make a row's off-thread
//!   count swing from one round to the next: by 8 % of its frame thread
//!   (one standard deviation) for `render/band_tick_busy`, whose frames are
//!   submitted back to back, over 174 recorded rounds. A median then needs
//!   an allowance (F-192 set one from an A/A battery, 3,032 instructions a
//!   frame), and still refused an A/A of that row about one time in twelve;
//!   on a quiet row the same allowance let real costs through: F-333's
//!   composite wait, which spun where base slept, read about 2.3 % of the
//!   frame thread under a 2.38 % bar.
//!
//! The host's and the core's rows are judged as before in every stage.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// The prefix of the workloads judged by the floor and read over the whole
/// span: the renderer's.
pub const FLOOR_PREFIX: &str = "render/";

/// Whether `workload` is judged by its floor (and its off-thread work over
/// the whole span, paired by round).
pub fn judged_by_floor(workload: &str) -> bool {
    workload.starts_with(FLOOR_PREFIX)
}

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
    /// The process's and the frame thread's instructions over the whole
    /// measured span: every measured frame and the waits between them.
    /// Read by the renderer's workloads only; 0 where not read (the other
    /// workloads, and rounds recorded before F-192 Part C).
    #[serde(default)]
    pub span_process_instructions: u64,
    #[serde(default)]
    pub span_thread_instructions: u64,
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

    /// Whether the run read its whole span.
    const fn has_span(&self) -> bool {
        self.span_process_instructions > 0
    }

    /// The same over the whole span.
    fn span_off_thread_per_frame(&self) -> f64 {
        (self.span_process_instructions as f64 - self.span_thread_instructions as f64)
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
    /// The floor change (a fraction) above which a render row's instruction
    /// rule flags it (comparison 1) or fails it (the pooled rounds).
    pub floor: f64,
    /// A side's floor is trusted only when its two lowest readings agree
    /// within this fraction of the lower (over the pooled rounds, its floor
    /// reading and the next).
    pub replicate: f64,
    /// Over the pooled rounds, a side's floor is its reading at this share
    /// of its rounds from the bottom, above 0 and below 1: at a quarter, of
    /// 30 rounds the 8th lowest (F-484). At 1 or more no floor is trusted.
    pub pooled_floor_quantile: f64,
    /// The pooled off-thread sign test's level: a head whose off-thread
    /// growth is no more than the instruction limit fails it with a chance of
    /// at most this (each round's growth above the limit no likelier than
    /// not).
    pub off_thread_alpha: f64,
    /// The workloads' absolute budgets (the ceiling rule).
    pub ceilings: &'static [Ceiling],
}

/// A workload's absolute budget: the frame-thread instructions per frame
/// head's lowest reading over the rounds may reach, in the release build the
/// check measures, whatever base reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ceiling {
    pub workload: &'static str,
    pub bar: f64,
    /// Where the budget comes from (a design's bar), for the failure message.
    pub source: &'static str,
}

/// One round: every workload once on each side.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub base: Vec<WorkloadRun>,
    pub head: Vec<WorkloadRun>,
}

/// The rounds' runs of `workloads` only, in each round's order.
pub fn select(rounds: &[Round], workloads: &[String]) -> Vec<Round> {
    let keep = |side: &[WorkloadRun]| {
        side.iter()
            .filter(|run| workloads.contains(&run.workload))
            .cloned()
            .collect()
    };
    rounds
        .iter()
        .map(|round| Round {
            base: keep(&round.base),
            head: keep(&round.head),
        })
        .collect()
}

/// Which comparison a judgement is for. It sets how a render row's
/// instruction and off-thread rules read; the host's and the core's rows
/// read the same in every stage (a pooled stage judges its one rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Comparison 1: a render row's instruction rule breaks when the change
    /// is above the instruction limit or the floor change above the floor
    /// limit (so it goes to comparison 2).
    First,
    /// Comparison 2's own rounds: every rule but a render row's
    /// instructions and off-thread work, which the pooled rounds judge.
    Second,
    /// The pooled rounds (comparison 1's and comparison 2's, and any added
    /// while a floor does not replicate): the instruction rule alone, for a
    /// render row the floor change above the floor limit, each side's floor
    /// its lower quartile (`Limits::pooled_floor_quantile`, F-484).
    Pooled,
    /// The pooled rounds of comparison 1 and comparison 2 (F-445): the
    /// off-thread rule alone, by a one-sided sign test. A row fails when at
    /// least [`sign_test_needed`] of its rounds read a growth above the
    /// instruction limit (no allowance for noise: the count is that).
    PooledOffThread,
}

/// A rule a workload can break.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    Instructions,
    OffThread,
    Allocations,
    Bytes,
    Ceiling,
}

impl Rule {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Instructions => "instructions",
            Self::OffThread => "off-thread",
            Self::Allocations => "allocations",
            Self::Bytes => "bytes",
            Self::Ceiling => "ceiling",
        }
    }
}

/// Which rules a workload broke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub instructions: bool,
    pub off_thread: bool,
    pub allocations: bool,
    pub bytes: bool,
    pub ceiling: bool,
}

impl Verdict {
    pub const fn fails(self) -> bool {
        self.instructions || self.off_thread || self.allocations || self.bytes || self.ceiling
    }

    /// The broken rules, in report order.
    pub fn rules(self) -> impl Iterator<Item = Rule> {
        [
            (self.instructions, Rule::Instructions),
            (self.off_thread, Rule::OffThread),
            (self.allocations, Rule::Allocations),
            (self.bytes, Rule::Bytes),
            (self.ceiling, Rule::Ceiling),
        ]
        .into_iter()
        .filter_map(|(broken, rule)| broken.then_some(rule))
    }

    pub fn label(self) -> String {
        if !self.fails() {
            return "ok".to_owned();
        }
        let rules: Vec<&str> = self.rules().map(Rule::name).collect();
        format!("FAIL {}", rules.join("+"))
    }
}

/// One workload's comparison over every round.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub workload: String,
    pub frames: u64,
    /// Rounds the row was judged over.
    pub rounds: usize,
    /// Median frame-thread instructions per frame over the rounds.
    pub base_instructions: f64,
    pub head_instructions: f64,
    /// The per-round ratios head / base, in round order.
    pub ratios: Vec<f64>,
    /// Median ratio minus one.
    pub change: f64,
    /// Largest ratio minus smallest.
    pub spread: f64,
    /// Each side's floor: its lowest frame-thread instructions per frame
    /// over the rounds; over the pooled rounds, its lower quartile.
    pub base_floor: f64,
    pub head_floor: f64,
    /// Head's floor over base's, minus one.
    pub floor_change: f64,
    /// Whether each side's floor reading and the next above it agree within
    /// `Limits::replicate` (one round never does): only then is the floor
    /// change trusted.
    pub replicated: bool,
    /// A render row over the pooled rounds whose floor did not replicate:
    /// its instructions are not judged ("not measured"), neither pass nor
    /// fail.
    pub unmeasured: bool,
    /// Whether the floor judges the row, and its off-thread work is read
    /// over the whole span and paired by round (a render row).
    pub by_floor: bool,
    /// Median off-thread instructions per frame (over the whole span when
    /// both sides read it, for a render row).
    pub base_off_thread: f64,
    pub head_off_thread: f64,
    /// Head's off-thread growth per frame, as a fraction of base's
    /// frame-thread instructions per frame: the difference of the medians,
    /// or for a render row the median of the rounds' differences.
    pub off_thread_change: f64,
    /// The bar that growth is held to, as the same fraction.
    pub off_thread_bar: f64,
    /// Rounds whose own growth (head minus base, per frame) is above the
    /// bar, and the count at which [`Stage::PooledOffThread`] fails the row.
    pub off_thread_above: usize,
    pub off_thread_needed: usize,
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
    /// The workload's ceiling (`Limits::ceilings`), if it has one.
    pub ceiling: Option<Ceiling>,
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
/// lists them, as `stage` reads the rules.
pub fn compare(rounds: &[Round], limits: Limits, stage: Stage) -> Result<Vec<Row>, Mismatch> {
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
        rows.push(row(name, &pairs, limits, stage));
    }
    Ok(rows)
}

/// The reading `rank` places from the bottom of `values` (0 the lowest; the
/// highest when there are fewer), and whether it and the next above it agree
/// within `within` of it (never without a next).
fn floor(values: &[f64], rank: usize, within: f64) -> (f64, bool) {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    match (sorted.get(rank), sorted.get(rank + 1)) {
        (Some(&at), Some(&next)) => (at, next - at <= within * at),
        (Some(&at), None) => (at, false),
        (None, _) => (sorted.last().copied().unwrap_or(f64::NAN), false),
    }
}

/// The floor's rank among `n` readings in `stage`: the lowest, or over the
/// pooled rounds the reading at `quantile` of them from the bottom (of 30 at
/// a quarter, the 8th lowest: rank 7).
fn floor_rank(n: usize, quantile: f64, stage: Stage) -> usize {
    if stage == Stage::Pooled {
        ((quantile * n as f64).ceil() as usize).saturating_sub(1)
    } else {
        0
    }
}

fn row(name: &str, pairs: &[(WorkloadRun, WorkloadRun)], limits: Limits, stage: Stage) -> Row {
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
    let by_floor = judged_by_floor(name);
    let rank = floor_rank(pairs.len(), limits.pooled_floor_quantile, stage);
    let side_floor = |side: fn(&(WorkloadRun, WorkloadRun)) -> &WorkloadRun| {
        floor(
            &pairs
                .iter()
                .map(|pair| side(pair).thread_per_frame())
                .collect::<Vec<_>>(),
            rank,
            limits.replicate,
        )
    };
    let (base_floor, base_replicated) = side_floor(|(base, _)| base);
    let (head_floor, head_replicated) = side_floor(|(_, head)| head);
    let floor_change = head_floor / base_floor - 1.0;
    let off = off_thread(by_floor, pairs, limits, base_instructions);
    let base_allocs = base_median(&allocs);
    let head_allocs = head_median(&allocs);
    let base_alloc_bytes = base_median(&bytes);
    let head_alloc_bytes = head_median(&bytes);
    let instructions = match (by_floor, stage) {
        (false, _) => change > limits.instructions,
        (true, Stage::First) => change > limits.instructions || floor_change > limits.floor,
        (true, Stage::Second | Stage::PooledOffThread) => false,
        (true, Stage::Pooled) => floor_change > limits.floor && base_replicated && head_replicated,
    };
    let needed = sign_test_needed(pairs.len(), limits.off_thread_alpha);
    let ceiling = limits
        .ceilings
        .iter()
        .find(|ceiling| ceiling.workload == name)
        .copied();
    let verdict = match stage {
        Stage::Pooled => Verdict {
            instructions,
            ..Verdict::default()
        },
        Stage::PooledOffThread => Verdict {
            // The driver pools render rows alone; any other row keeps its median rule.
            off_thread: if by_floor {
                off.above >= needed
            } else {
                off.change > off.bar
            },
            ..Verdict::default()
        },
        Stage::First | Stage::Second => Verdict {
            instructions,
            // A render row's off-thread work in comparison 2 is judged over the pooled rounds.
            off_thread: !(by_floor && stage == Stage::Second) && off.change > off.bar,
            allocations: head_allocs - base_allocs > limits.allocs_per_frame,
            bytes: head_alloc_bytes - base_alloc_bytes > limits.bytes_per_frame,
            // Head's lowest reading: noise on a loaded machine mostly adds
            // instructions (The floor).
            ceiling: ceiling.is_some_and(|ceiling| head_floor > ceiling.bar),
        },
    };
    let min = |values: Vec<f64>| values.into_iter().fold(f64::INFINITY, f64::min);
    Row {
        workload: name.to_owned(),
        frames: pairs[0].0.frames,
        rounds: pairs.len(),
        base_instructions,
        head_instructions: head_median(&WorkloadRun::thread_per_frame),
        ratios,
        change,
        spread,
        base_floor,
        head_floor,
        floor_change,
        replicated: base_replicated && head_replicated,
        unmeasured: by_floor && stage == Stage::Pooled && !(base_replicated && head_replicated),
        by_floor,
        base_off_thread: off.base,
        head_off_thread: off.head,
        off_thread_change: off.change,
        off_thread_bar: off.bar,
        off_thread_above: off.above,
        off_thread_needed: needed,
        base_allocs,
        head_allocs,
        base_alloc_bytes,
        head_alloc_bytes,
        base_published: base_median(&published) as u64,
        head_published: head_median(&published) as u64,
        base_wall_min: min(pairs.iter().map(|(base, _)| wall(base)).collect()),
        head_wall_min: min(pairs.iter().map(|(_, head)| wall(head)).collect()),
        ceiling,
        verdict,
        gates: !pairs
            .iter()
            .any(|(base, head)| base.advisory || head.advisory),
    }
}

/// A row's off-thread reading: each side's median per frame, head's growth
/// as a fraction of base's frame thread, the bar that growth must not pass,
/// and how many rounds' own growth is above it.
struct OffThread {
    base: f64,
    head: f64,
    change: f64,
    bar: f64,
    above: usize,
}

/// For a render row (`by_floor`), over the whole span when both sides of a
/// round read it, and paired by round: the growth is the median of the
/// rounds' differences. For any other row, from the frames' own brackets:
/// the difference of the sides' medians. Both against the instruction
/// limit; a render row's noise is the pooled sign test's business.
fn off_thread(
    by_floor: bool,
    pairs: &[(WorkloadRun, WorkloadRun)],
    limits: Limits,
    base_instructions: f64,
) -> OffThread {
    let readings: Vec<(f64, f64)> = pairs
        .iter()
        .map(|(base, head)| {
            if by_floor && base.has_span() && head.has_span() {
                (
                    base.span_off_thread_per_frame(),
                    head.span_off_thread_per_frame(),
                )
            } else {
                (base.off_thread_per_frame(), head.off_thread_per_frame())
            }
        })
        .collect();
    let base = median(&readings.iter().map(|(b, _)| *b).collect::<Vec<_>>());
    let head = median(&readings.iter().map(|(_, h)| *h).collect::<Vec<_>>());
    let change = if by_floor {
        median(&readings.iter().map(|(b, h)| h - b).collect::<Vec<_>>()) / base_instructions
    } else {
        (head - base) / base_instructions
    };
    let bar = limits.instructions;
    let above = readings
        .iter()
        .filter(|(b, h)| (h - b) / base_instructions > bar)
        .count();
    OffThread {
        base,
        head,
        change,
        bar,
        above,
    }
}

/// The most rounds [`upper_tail`] takes: P(Bin(n, 1/2) = 0) = 2^-n is still a
/// normal `f64` there. A pool holds at most a few dozen rounds.
pub const MAX_TAIL_ROUNDS: usize = 1_000;

/// The chance that at least `k` of `n` fair coin flips land heads:
/// P(Bin(n, 1/2) >= k).
///
/// # Panics
///
/// When `n` is above [`MAX_TAIL_ROUNDS`].
pub fn upper_tail(n: usize, k: usize) -> f64 {
    assert!(
        n <= MAX_TAIL_ROUNDS,
        "a sign test over {n} rounds (at most {MAX_TAIL_ROUNDS})"
    );
    if k > n {
        return 0.0;
    }
    // P(Bin(n, 1/2) = j), each from the last: exact to rounding, no integer overflow.
    let mut term = 0.5f64.powi(n as i32);
    let mut sum = 0.0;
    for j in 0..=n {
        if j > 0 {
            term = term * (n - j + 1) as f64 / j as f64;
        }
        if j >= k {
            sum += term;
        }
    }
    sum.min(1.0)
}

/// The fewest of `n` rounds above the bar that fail a row at level `alpha`.
///
/// It is the one-sided sign test's count: the smallest `k` with
/// P(Bin(n, 1/2) >= k) <= `alpha`, or `n + 1` (never) when even all `n`
/// would not be that unlikely.
///
/// # Panics
///
/// When `n` is above [`MAX_TAIL_ROUNDS`], as [`upper_tail`] does.
pub fn sign_test_needed(n: usize, alpha: f64) -> usize {
    (0..=n)
        .find(|&k| upper_tail(n, k) <= alpha)
        .unwrap_or(n + 1)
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
    if row.unmeasured {
        "not measured".to_owned()
    } else if row.gates {
        row.verdict.label()
    } else {
        format!("advisory ({})", row.verdict.label())
    }
}

/// The floor cell: the floor change, and `?` when it does not replicate.
fn floor_cell(row: &Row) -> String {
    format!(
        "{:+.3}%{}",
        row.floor_change * 100.0,
        if row.replicated { " " } else { "?" }
    )
}

/// What `stage` judges, for the report's header.
const fn stage_note(stage: Stage) -> &'static str {
    match stage {
        Stage::First => {
            "render rows: the instruction rule also breaks on a floor change above the floor limit"
        }
        Stage::Second => {
            "render rows: every rule but instructions and off-thread work (the pooled rounds \
             judge both)"
        }
        Stage::Pooled => {
            "the pooled rounds: the instruction rule alone, by the floor change, each side's floor \
             read higher up its rounds (the limits line says where; ? = the floor does not \
             replicate)"
        }
        Stage::PooledOffThread => {
            "the pooled rounds: the off-thread rule alone, by a one-sided sign test: a row fails \
             when enough of its rounds read a growth above the instruction limit"
        }
    }
}

/// The pooled stages' notes: the sign test's count per row, or a render
/// row's median change the floor pool shows and does not judge.
fn pooled_notes(out: &mut String, rows: &[Row], limits: Limits, stage: Stage) {
    if stage == Stage::PooledOffThread {
        let alpha = limits.off_thread_alpha * 100.0;
        // The count is a render row's rule; any other row keeps its median rule here.
        for row in rows.iter().filter(|row| row.by_floor) {
            let _ = writeln!(
                out,
                "note: {}: {} of {} rounds read an off-thread growth above its bar ({:+.3} %); the \
                 rule fails it at {} (a one-sided sign test at {alpha:.2} %); median growth {:+.3} %",
                row.workload,
                row.off_thread_above,
                row.rounds,
                row.off_thread_bar * 100.0,
                row.off_thread_needed,
                row.off_thread_change * 100.0,
            );
        }
    }
    if stage == Stage::Pooled {
        // The pooled rounds judge a render row by its floor alone (F-192): a
        // median change above the limit is shown, not judged.
        for row in rows.iter().filter(|row| {
            row.by_floor && !row.unmeasured && !row.fails() && row.change > limits.instructions
        }) {
            let _ = writeln!(
                out,
                "note: {}'s median change over the pooled rounds is {:+.3} %, above the \
                 {:.2} % limit; its floor ({:+.3} %) is what the pooled rounds judge, and it passes",
                row.workload,
                row.change * 100.0,
                limits.instructions * 100.0,
                row.floor_change * 100.0,
            );
        }
    }
}

/// The report: one line per workload, then the failing workloads by name.
pub fn report(rows: &[Row], limits: Limits, rounds: usize, stage: Stage) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "kui-ab: {rounds} rounds; limits: frame-thread instructions +{:.2} %, off-thread \
         growth +{:.2} % of base's frame thread, allocations +{} per frame, bytes +{} per \
         frame; render rows: floor +{:.2} % (each side's lowest reading, over the pooled \
         rounds its reading {:.0} % of the way up its rounds; trusted when it and the next \
         agree within {:.2} %), off-thread over the whole span, paired by round",
        limits.instructions * 100.0,
        limits.instructions * 100.0,
        limits.allocs_per_frame,
        limits.bytes_per_frame,
        limits.floor * 100.0,
        limits.pooled_floor_quantile * 100.0,
        limits.replicate * 100.0,
    );
    let _ = writeln!(out, "kui-ab: {}", stage_note(stage));
    let _ = writeln!(
        out,
        "{:<22} {:>6} {:>11} {:>14} {:>14} {:>9} {:>8} {:>10} {:>9} {:>19} {:>23} {:>19}  verdict",
        "workload",
        "frames",
        "pub b>h",
        "base instr/f",
        "head instr/f",
        "change",
        "spread",
        "floor",
        "off-thr",
        "allocs/f base>head",
        "bytes/f base>head",
        "wall min/f us b>h",
    );
    for row in rows {
        let _ = writeln!(
            out,
            "{:<22} {:>6} {:>11} {:>14.0} {:>14.0} {:>+8.3}% {:>7.3}% {:>10} {:>+8.3}% {:>19} \
             {:>23} {:>19}  {}",
            row.workload,
            row.frames,
            format!("{}>{}", row.base_published, row.head_published),
            row.base_instructions,
            row.head_instructions,
            row.change * 100.0,
            row.spread * 100.0,
            floor_cell(row),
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
    // The pooled stages do not judge a ceiling, and their floor is not the lowest reading.
    if matches!(stage, Stage::First | Stage::Second) {
        for row in rows {
            let Some(ceiling) = row.ceiling else {
                continue;
            };
            let _ = writeln!(
                out,
                "ceiling: {} head's lowest {:.0} frame-thread instructions a frame, bar {:.0} ({}; {})",
                row.workload,
                row.head_floor,
                ceiling.bar,
                if row.verdict.ceiling { "over" } else { "under" },
                ceiling.source,
            );
        }
    }
    pooled_notes(&mut out, rows, limits, stage);
    let unmeasured: Vec<&str> = rows
        .iter()
        .filter(|row| row.unmeasured)
        .map(|row| row.workload.as_str())
        .collect();
    if !unmeasured.is_empty() {
        let _ = writeln!(
            out,
            "not measured (the floor did not replicate): {}",
            unmeasured.join(", ")
        );
    }
    let failing = failing(rows);
    if failing.is_empty() && !unmeasured.is_empty() {
        let _ = writeln!(
            out,
            "result: not measured ({} of {} workloads)",
            unmeasured.len(),
            rows.len()
        );
    } else if failing.is_empty() {
        let _ = writeln!(out, "result: pass ({} workloads)", rows.len());
    } else {
        let names: Vec<&str> = rows
            .iter()
            .filter(|row| row.fails())
            .map(|row| row.workload.as_str())
            .collect();
        let _ = writeln!(
            out,
            "result: FAIL ({} of {} workloads): {}",
            names.len(),
            rows.len(),
            describe(&failing)
        );
    }
    out
}

/// The failing gating workloads with the rules each broke, in report order.
pub fn failing(rows: &[Row]) -> Vec<(String, Rule)> {
    rows.iter()
        .filter(|row| row.fails())
        .flat_map(|row| row.verdict.rules().map(|rule| (row.workload.clone(), rule)))
        .collect()
}

/// `w (rule+rule), v (rule)`: workloads with their rules, in the order given.
pub fn describe(pairs: &[(String, Rule)]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for (workload, rule) in pairs {
        match groups.iter_mut().find(|(name, _)| name == workload) {
            Some((_, rules)) => rules.push(rule.name()),
            None => groups.push((workload, vec![rule.name()])),
        }
    }
    groups
        .iter()
        .map(|(name, rules)| format!("{name} ({})", rules.join("+")))
        .collect::<Vec<_>>()
        .join(", ")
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
             bytes={:.0}>{:.0} rounds={} floor={:+.3}% floors={:.0}>{:.0} replicated={} \
             by_floor={} gates={} off_thread_above={}/{} verdict={}",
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
            row.rounds,
            row.floor_change * 100.0,
            row.base_floor,
            row.head_floor,
            row.replicated,
            row.by_floor,
            row.gates,
            row.off_thread_above,
            row.rounds,
            if row.unmeasured {
                "not-measured".to_owned()
            } else {
                row.verdict.label().replace(' ', "-")
            },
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
        floor: 0.0075,
        replicate: 0.003,
        pooled_floor_quantile: 0.25,
        off_thread_alpha: 0.05,
        ceilings: &[],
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
            span_process_instructions: 0,
            span_thread_instructions: 0,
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
        let rows = compare(&rounds, LIMITS, Stage::First).unwrap();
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
        let rows = compare(&rounds, LIMITS, Stage::First).unwrap();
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
        assert!(!compare(&at, limits, Stage::First).unwrap()[0].fails());
        let above = vec![round(&[(1_000_000, 50)], &[(1_012_600, 50)]); 3];
        assert!(
            compare(&above, limits, Stage::First).unwrap()[0]
                .verdict
                .instructions
        );
    }

    #[test]
    fn a_faster_head_passes() {
        let rounds = vec![round(&[(1_000_000, 50)], &[(500_000, 20)]); 3];
        let rows = compare(&rounds, LIMITS, Stage::First).unwrap();
        assert!((rows[0].change + 0.5).abs() < 1e-12);
        assert!(!rows[0].fails());
    }

    #[test]
    fn work_moved_off_the_frame_thread_fails() {
        // Head halves the frame thread and moves the half to another
        // thread: the process total is unchanged.
        let mut r = round(&[(1_000_000, 50)], &[(1_000_000, 50)]);
        r.head[0].thread_instructions = 500_000;
        let rows = compare(&vec![r.clone(); 3], LIMITS, Stage::First).unwrap();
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
        assert!(!compare(&vec![both; 3], LIMITS, Stage::First).unwrap()[0].fails());
    }

    #[test]
    fn the_allocation_limit_is_absolute_per_frame() {
        // 100 frames: 50 more allocations is +0.5 per frame, on the limit.
        let on = vec![round(&[(1_000_000, 100_000)], &[(1_000_000, 100_050)]); 3];
        let rows = compare(&on, LIMITS, Stage::First).unwrap();
        assert!(!rows[0].verdict.allocations, "{rows:?}");
        // One more is above it, however large the per-frame count: 0.05 %.
        let above = vec![round(&[(1_000_000, 100_000)], &[(1_000_000, 100_051)]); 3];
        let rows = compare(&above, LIMITS, Stage::First).unwrap();
        assert!(rows[0].verdict.allocations && rows[0].fails());
    }

    #[test]
    fn the_byte_limit_is_absolute_per_frame() {
        let mut r = round(&[(1_000_000, 50)], &[(1_000_000, 50)]);
        r.head[0].alloc_bytes += 6_400;
        assert!(!compare(&vec![r.clone(); 3], LIMITS, Stage::First).unwrap()[0].fails());
        r.head[0].alloc_bytes += 1;
        let rows = compare(&vec![r; 3], LIMITS, Stage::First).unwrap();
        assert_eq!(rows[0].verdict.label(), "FAIL bytes");
    }

    #[test]
    fn the_label_names_every_broken_rule() {
        // +9.5 allocations and +152 bytes per frame.
        let both = vec![round(&[(1_000_000, 50)], &[(2_000_000, 1_000)]); 3];
        let rows = compare(&both, LIMITS, Stage::First).unwrap();
        assert_eq!(
            rows[0].verdict.label(),
            "FAIL instructions+allocations+bytes"
        );
    }

    #[test]
    fn workloads_that_differ_between_the_sides_need_a_person() {
        assert_eq!(compare(&[], LIMITS, Stage::First), Err(Mismatch::NoRounds));
        let mut frames = round(&[(1, 1)], &[(1, 1)]);
        frames.head[0].frames = 99;
        let error = compare(&[frames], LIMITS, Stage::First).unwrap_err();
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
            compare(&[missing], LIMITS, Stage::First),
            Err(Mismatch::Missing { workload, .. }) if workload == "w1"
        ));
        let extra = round(&[(1, 1)], &[(1, 1), (1, 1)]);
        let error = compare(&[extra], LIMITS, Stage::First).unwrap_err();
        assert!(matches!(&error, Mismatch::Missing { workload, .. } if workload == "w1"));
        assert!(error.needs_a_person());
        let zero = round(&[(0, 1)], &[(1, 1)]);
        let error = compare(&[zero], LIMITS, Stage::First).unwrap_err();
        assert!(matches!(error, Mismatch::Zero { .. }));
        assert!(!error.needs_a_person());
    }

    #[test]
    fn a_published_frame_count_that_differs_needs_a_person_unless_advisory() {
        let mut r = round(&[(1_000, 1)], &[(1_000, 1)]);
        r.head[0].published = 99;
        let error = compare(&[r.clone()], LIMITS, Stage::First).unwrap_err();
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
        let rows = compare(&[r], LIMITS, Stage::First).unwrap();
        assert_eq!((rows[0].base_published, rows[0].head_published), (100, 99));
    }

    #[test]
    fn an_advisory_workload_is_reported_and_never_fails() {
        let mut r = round(&[(1_000_000, 50)], &[(2_000_000, 1_000)]);
        r.head[0].advisory = true;
        let rows = compare(&vec![r; 3], LIMITS, Stage::First).unwrap();
        assert!(rows[0].verdict.fails());
        assert!(!rows[0].gates && !rows[0].fails());
        let text = report(&rows, LIMITS, 3, Stage::First);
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
        let rows = compare(&rounds, LIMITS, Stage::First).unwrap();
        let text = report(&rows, LIMITS, 3, Stage::First);
        assert!(
            text.contains("result: FAIL (1 of 2 workloads): w1 (instructions)"),
            "{text}"
        );
        assert!(text.contains("+10.000%"), "{text}");
        assert!(text.contains("100>100"), "published per side: {text}");
        assert_eq!(failing(&rows), vec![("w1".to_owned(), Rule::Instructions)]);
        let pass = report(&rows[..1], LIMITS, 3, Stage::First);
        assert!(pass.contains("result: pass (1 workloads)"), "{pass}");
        assert!(pass.lines().nth(3).unwrap().starts_with("w0 "), "{pass}");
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
        let rows = compare(&rounds, LIMITS, Stage::First).unwrap();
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

    /// Rounds of one workload `name`: frame-thread totals per round for each
    /// side (100 frames, so 1_000_000 is 10_000 per frame).
    fn rounds_of(name: &str, base: &[u64], head: &[u64]) -> Vec<Round> {
        base.iter()
            .zip(head)
            .map(|(&b, &h)| Round {
                base: vec![run(name, b, 50)],
                head: vec![run(name, h, 50)],
            })
            .collect()
    }

    /// The ceiling rule: head's lowest frame-thread instructions per frame
    /// against the workload's own bar, whatever base reads, in both
    /// comparisons; a workload with no bar has none, and the pooled stages
    /// leave it to them.
    #[test]
    fn a_head_over_its_ceiling_fails_whatever_base_reads() {
        let limits = Limits {
            ceilings: &[Ceiling {
                workload: "render/x",
                bar: 10_000.0,
                source: "a test's budget",
            }],
            ..LIMITS
        };
        // 100 frames: 1_000_000 is 10_000 a frame, on the bar.
        let on = rounds_of("render/x", &[1_000_000; 3], &[1_000_000; 3]);
        let rows = compare(&on, limits, Stage::First).unwrap();
        assert!(!rows[0].fails(), "{rows:?}");
        assert_eq!(rows[0].ceiling.map(|ceiling| ceiling.bar), Some(10_000.0));
        // One instruction a frame over, on both sides: no other rule fails.
        let over = rounds_of("render/x", &[1_000_100; 3], &[1_000_100; 3]);
        for stage in [Stage::First, Stage::Second] {
            let row = &compare(&over, limits, stage).unwrap()[0];
            let ceiling = Verdict {
                ceiling: true,
                ..Verdict::default()
            };
            assert_eq!(row.verdict, ceiling, "{stage:?}");
            assert_eq!(row.verdict.label(), "FAIL ceiling");
        }
        for stage in [Stage::Pooled, Stage::PooledOffThread] {
            let rows = compare(&over, limits, stage).unwrap();
            assert!(!rows[0].fails(), "{stage:?}");
            // Nor do their reports print it: their floor is not the lowest reading.
            assert!(
                !report(&rows, limits, 3, stage).contains("ceiling:"),
                "{stage:?}"
            );
        }
        // Base's reading does not count: a head on the bar passes over a base
        // above it.
        let base_over = rounds_of("render/x", &[1_100_000; 3], &[1_000_000; 3]);
        let row = &compare(&base_over, limits, Stage::First).unwrap()[0];
        assert!(!row.fails(), "{row:?}");
        // Head's lowest reading judges: one quiet round under the bar passes
        // (comparison 2, where a render row's instructions are the pool's).
        let noisy = rounds_of(
            "render/x",
            &[1_000_000; 3],
            &[1_200_000, 990_000, 1_200_000],
        );
        let row = &compare(&noisy, limits, Stage::Second).unwrap()[0];
        assert!(!row.verdict.ceiling, "{row:?}");
        // Another workload has no bar, though its name starts with the one that has.
        let other = rounds_of("render/x_other", &[2_000_000; 3], &[2_000_000; 3]);
        let row = &compare(&other, limits, Stage::First).unwrap()[0];
        assert_eq!(row.ceiling, None);
        assert!(!row.fails());
        // The report names the bar and head's reading.
        let rows = compare(&over, limits, Stage::First).unwrap();
        let text = report(&rows, limits, 3, Stage::First);
        assert!(
            text.contains(
                "ceiling: render/x head's lowest 10001 frame-thread instructions a frame, \
                 bar 10000 (over; a test's budget)"
            ),
            "{text}"
        );
        assert!(
            text.contains("result: FAIL (1 of 1 workloads): render/x (ceiling)"),
            "{text}"
        );
    }

    #[test]
    fn only_render_rows_are_judged_by_the_floor() {
        assert!(judged_by_floor("render/rrect_tick"));
        assert!(!judged_by_floor("host/idle_tick") && !judged_by_floor("core/cell_store"));
        assert!(!judged_by_floor("w0"));
    }

    #[test]
    fn a_floor_is_trusted_when_its_two_lowest_readings_agree() {
        assert_eq!(floor(&[105.0, 100.0, 100.25], 0, 0.003), (100.0, true));
        assert_eq!(floor(&[100.0, 100.5], 0, 0.003), (100.0, false));
        assert!(!floor(&[100.0], 0, 0.003).1, "one reading never replicates");
        assert!(floor(&[], 0, 0.003).0.is_nan());
        // At a higher rank, the reading there and the next.
        assert_eq!(
            floor(&[99.0, 105.0, 100.0, 100.25], 1, 0.003),
            (100.0, true)
        );
        assert_eq!(floor(&[99.0, 101.0, 100.0], 1, 0.003), (100.0, false));
        assert_eq!(floor(&[99.0, 100.0], 1, 0.003), (100.0, false));
    }

    #[test]
    fn the_pooled_floor_is_the_lower_quartile() {
        assert_eq!(floor_rank(30, 0.25, Stage::Pooled), 7);
        assert_eq!(floor_rank(18, 0.25, Stage::Pooled), 4);
        assert_eq!(floor_rank(90, 0.25, Stage::Pooled), 22);
        assert_eq!(floor_rank(4, 0.25, Stage::Pooled), 0);
        assert_eq!(floor_rank(1, 0.25, Stage::Pooled), 0);
        // Every other stage reads the lowest.
        for stage in [Stage::First, Stage::Second, Stage::PooledOffThread] {
            assert_eq!(floor_rank(30, 0.25, stage), 0);
        }
    }

    /// `quads_145k_class_flip`'s shape under load (F-485): most readings near
    /// 151,600 a frame and a few about 1.1 % lower, which one side catches more often.
    fn dipping_rounds(base_dips: usize, head_dips: usize, head_shift: f64) -> Vec<Round> {
        (0..30_u64)
            .map(|i| {
                let level = |dips: usize, shift: f64| {
                    let per_frame = if (i as usize) < dips {
                        149_900.0
                    } else {
                        151_600.0 + (i % 5) as f64 * 40.0
                    };
                    (per_frame * (1.0 + shift) * 100.0) as u64
                };
                Round {
                    base: vec![run("render/x", level(base_dips, 0.0), 50)],
                    head: vec![run("render/x", level(head_dips, head_shift), 50)],
                }
            })
            .collect()
    }

    #[test]
    fn the_pooled_floor_reads_through_one_sides_dips_and_still_sees_a_cost() {
        // Base dips in 4 rounds of 30, head in none: the lowest readings say +1.1 % and
        // agree, so the lowest-reading floor would refuse an unchanged build.
        let unchanged = &compare(&dipping_rounds(4, 0, 0.0), LIMITS, Stage::Pooled).unwrap()[0];
        assert!(unchanged.replicated && !unchanged.fails(), "{unchanged:?}");
        assert!(unchanged.floor_change.abs() < 0.001, "{unchanged:?}");
        // A lone dip on one side: the lowest two would not agree (could not measure).
        let lone = &compare(&dipping_rounds(1, 0, 0.0), LIMITS, Stage::Pooled).unwrap()[0];
        assert!(
            lone.replicated && !lone.unmeasured && !lone.fails(),
            "{lone:?}"
        );
        // A real +1 % on head, dips and all, fails.
        let cost = &compare(&dipping_rounds(4, 2, 0.01), LIMITS, Stage::Pooled).unwrap()[0];
        assert!(cost.replicated && cost.fails(), "{cost:?}");
        assert!((cost.floor_change - 0.01).abs() < 0.001, "{cost:?}");
        // Comparison 1 still reads the lowest, so it flags the dipping row.
        let first = &compare(&dipping_rounds(4, 0, 0.0), LIMITS, Stage::First).unwrap()[0];
        assert!(
            first.verdict.instructions && first.floor_change > 0.01,
            "{first:?}"
        );
    }

    /// The rule's limit (the A/B check notes, "The floor"): a low level
    /// that holds a quarter or more of one side's rounds and fewer of the
    /// other's still reads as the whole gap between the levels.
    #[test]
    fn a_low_level_past_a_quarter_of_one_sides_rounds_reads_as_a_cost() {
        // Unchanged work, base on the low level in 10 rounds of 30 and head in 2: base's
        // lower quartile (the 8th lowest) is on it and head's is not, each agrees with the
        // next, and the row is refused at about +1.2 %.
        let straddle = &compare(&dipping_rounds(10, 2, 0.0), LIMITS, Stage::Pooled).unwrap()[0];
        assert!(straddle.replicated && straddle.fails(), "{straddle:?}");
        assert!(
            straddle.floor_change > 0.01 && straddle.floor_change < 0.0125,
            "{straddle:?}"
        );
    }

    #[test]
    fn the_floor_flags_a_render_row_the_median_lets_pass() {
        // Ratios 1.009, 0.999 and 1.0: the median change is 0. Base's
        // floor is 10_000 per frame and head's 10_090: +0.9 %.
        let base = [1_000_000, 1_010_000, 1_010_000];
        let head = [1_009_000, 1_009_000, 1_010_000];
        let rows = compare(&rounds_of("render/x", &base, &head), LIMITS, Stage::First).unwrap();
        let row = &rows[0];
        assert!(row.change.abs() < 1e-12, "{row:?}");
        assert!((row.floor_change - 0.009).abs() < 1e-12, "{row:?}");
        assert_eq!((row.base_floor, row.head_floor), (10_000.0, 10_090.0));
        assert!(row.by_floor && row.verdict.instructions && row.fails());
        // Base's two lowest (10_000 and 10_100) are 1 % apart.
        assert!(!row.replicated);
        // A host or core row with the same readings is judged by the median.
        let rows = compare(&rounds_of("core/x", &base, &head), LIMITS, Stage::First).unwrap();
        assert!(!rows[0].by_floor && !rows[0].fails(), "{rows:?}");
    }

    #[test]
    fn each_stage_reads_a_render_rows_instruction_rule_its_own_way() {
        // Every ratio 1.02 and the floor +2 %, plus a whole allocation per
        // frame (16 bytes: within the byte limit).
        let rounds: Vec<Round> = (0..3)
            .map(|_| Round {
                base: vec![run("render/x", 1_000_000, 50)],
                head: vec![run("render/x", 1_020_000, 150)],
            })
            .collect();
        let first = &compare(&rounds, LIMITS, Stage::First).unwrap()[0];
        assert_eq!(first.verdict.label(), "FAIL instructions+allocations");
        // Comparison 2's own rounds leave instructions to the pool.
        let second = &compare(&rounds, LIMITS, Stage::Second).unwrap()[0];
        assert_eq!(second.verdict.label(), "FAIL allocations");
        // The pool judges instructions alone, by the floor.
        let pooled = &compare(&rounds, LIMITS, Stage::Pooled).unwrap()[0];
        assert_eq!(pooled.verdict.label(), "FAIL instructions");
        assert!(pooled.replicated);
        // A floor change on the limit passes in the pool (1.25 %, as the
        // median's test reads it), and one above it fails.
        let limits = Limits {
            floor: 0.0125,
            ..LIMITS
        };
        let on = rounds_of("render/x", &[1_000_000; 3], &[1_012_500; 3]);
        assert!(!compare(&on, limits, Stage::Pooled).unwrap()[0].fails());
        let above = rounds_of("render/x", &[1_000_000; 3], &[1_012_600; 3]);
        assert!(compare(&above, limits, Stage::Pooled).unwrap()[0].fails());
        // A host row reads the median in every stage.
        let host = rounds_of("host/x", &[1_000_000; 3], &[1_020_000; 3]);
        for stage in [Stage::First, Stage::Second, Stage::Pooled] {
            assert!(
                compare(&host, LIMITS, stage).unwrap()[0]
                    .verdict
                    .instructions
            );
        }
    }

    #[test]
    fn the_pooled_report_notes_a_passing_floor_under_a_median_over_the_limit() {
        // Ratios 1.005 twice, 1.006 and five of 1.02: the median change is
        // +2 %; head's floor (its 2nd lowest of 8) is 10_050 per frame (+0.5 %,
        // under the 0.75 % limit), and it and the next agree.
        let base = [1_000_000; 8];
        let head = [
            1_005_000, 1_005_000, 1_006_000, 1_020_000, 1_020_000, 1_020_000, 1_020_000, 1_020_000,
        ];
        let rounds = rounds_of("render/x", &base, &head);
        let rows = compare(&rounds, LIMITS, Stage::Pooled).unwrap();
        let row = &rows[0];
        assert!(row.replicated && !row.unmeasured && !row.fails(), "{row:?}");
        assert!((row.change - 0.02).abs() < 1e-12, "{row:?}");
        let text = report(&rows, LIMITS, rounds.len(), Stage::Pooled);
        assert!(
            text.contains(
                "note: render/x's median change over the pooled rounds is +2.000 %, above the \
                 1.00 % limit; its floor (+0.500 %) is what the pooled rounds judge, and it passes"
            ),
            "{text}"
        );
        // Only the pool's report carries it, and only for a row that passes.
        let first = compare(&rounds, LIMITS, Stage::First).unwrap();
        assert!(!report(&first, LIMITS, rounds.len(), Stage::First).contains("note:"));
        let over = rounds_of("render/x", &base, &[1_020_000; 8]);
        let failing = compare(&over, LIMITS, Stage::Pooled).unwrap();
        assert!(failing[0].fails());
        assert!(!report(&failing, LIMITS, over.len(), Stage::Pooled).contains("note:"));
    }

    #[test]
    fn render_off_thread_reads_the_whole_span_paired_by_round() {
        // The brackets see nothing off the frame thread; the span sees
        // 2_000 more per frame on head: 20 % of base's frame thread.
        let span = |thread: u64, off: u64| {
            let mut r = run("render/x", 1_000_000, 50);
            r.span_thread_instructions = thread;
            r.span_process_instructions = thread + off;
            r
        };
        let rounds = vec![
            Round {
                base: vec![span(3_000_000, 100_000)],
                head: vec![span(3_000_000, 300_000)],
            };
            3
        ];
        let row = &compare(&rounds, LIMITS, Stage::First).unwrap()[0];
        assert!((row.off_thread_change - 0.2).abs() < 1e-12, "{row:?}");
        assert_eq!(row.verdict.label(), "FAIL off-thread");
        // A host row reads the brackets only.
        let mut host = rounds.clone();
        for round in &mut host {
            round.base[0].workload = "host/x".to_owned();
            round.head[0].workload = "host/x".to_owned();
        }
        assert!(!compare(&host, LIMITS, Stage::First).unwrap()[0].fails());
        // Paired by round: round 3's off-thread work is high on both sides,
        // round 2's only on head. The rounds' differences are 100, 9_100
        // and 100 per frame (median 100, 1 %: on the limit), where the
        // medians of the sides would differ by 9_100.
        let off = |base_off: u64, head_off: u64| Round {
            base: vec![span(1_000_000, base_off * 100)],
            head: vec![span(1_000_000, head_off * 100)],
        };
        let paired = vec![off(0, 100), off(0, 9_100), off(9_000, 9_100)];
        let row = &compare(&paired, LIMITS, Stage::First).unwrap()[0];
        assert!((row.off_thread_change - 0.01).abs() < 1e-12, "{row:?}");
        assert!(!row.fails(), "{row:?}");
        // Without the span (rounds from before it was read) the brackets
        // stand in, still paired.
        let mut old = paired;
        for round in &mut old {
            for side in [&mut round.base, &mut round.head] {
                side[0].process_instructions = side[0].span_process_instructions
                    - side[0].span_thread_instructions
                    + side[0].thread_instructions;
                side[0].span_process_instructions = 0;
                side[0].span_thread_instructions = 0;
            }
        }
        let row = &compare(&old, LIMITS, Stage::First).unwrap()[0];
        assert!((row.off_thread_change - 0.01).abs() < 1e-12, "{row:?}");
    }

    #[test]
    fn the_sign_test_needs_the_fewest_rounds_whose_tail_is_within_the_level() {
        // P(Bin(18, 1/2) >= 15) = (816 + 153 + 18 + 1) / 2^18; >= 14 adds C(18, 14) = 3,060.
        assert!((upper_tail(18, 15) - 988.0 / 262_144.0).abs() < 1e-15);
        assert!((upper_tail(18, 14) - 4_048.0 / 262_144.0).abs() < 1e-15);
        assert_eq!(upper_tail(18, 0), 1.0);
        assert_eq!(upper_tail(18, 19), 0.0);
        assert_eq!(sign_test_needed(18, 0.01), 15);
        // The pools a comparison can hold: 6 + 24 (the plan), 6 + 12 and 6 + 6 (archives from
        // before F-445), and larger ones.
        assert_eq!(sign_test_needed(12, 0.01), 11);
        assert_eq!(sign_test_needed(24, 0.01), 19);
        assert_eq!(sign_test_needed(30, 0.01), 22);
        // Six rounds can never reach 1 % (2^-6 is 1.56 %): the test never fails them.
        assert_eq!(sign_test_needed(6, 0.01), 7);
        // The gate's level, 5 %: P(Bin(30, 1/2) >= 20) = 4.94 %, and >= 19 is 10.0 %.
        assert_eq!(sign_test_needed(30, 0.05), 20);
        assert!((upper_tail(30, 20) - 0.049_368).abs() < 1e-6);
        assert_eq!(sign_test_needed(18, 0.05), 13);
        assert_eq!(sign_test_needed(12, 0.05), 10);
        for alpha in [0.01, 0.05] {
            for n in 1..=40 {
                let k = sign_test_needed(n, alpha);
                assert!(k > n || upper_tail(n, k) <= alpha, "n {n} k {k}");
                assert!(
                    k == 0 || upper_tail(n, k - 1) > alpha,
                    "n {n} k {k}: not the smallest"
                );
            }
        }
        // Pools far past where C(n, j) overflows a u128 (n near 124) stay exact to rounding:
        // for an even n, P(>= n/2) + P(>= n/2 + 1) = 1 by symmetry.
        for n in [126, 200, MAX_TAIL_ROUNDS] {
            assert!((upper_tail(n, 0) - 1.0).abs() < 1e-12, "n {n}");
            let halves = upper_tail(n, n / 2) + upper_tail(n, n / 2 + 1);
            assert!((halves - 1.0).abs() < 1e-12, "n {n}: {halves}");
            assert!(upper_tail(n, n) > 0.0, "n {n}: 2^-n underflowed");
        }
        // P(Bin(200, 1/2) >= 113) = 3.84 %, and >= 112 is 5.18 %.
        assert_eq!(sign_test_needed(200, 0.05), 113);
        assert!((upper_tail(200, 113) - 0.038_418_816).abs() < 1e-9);
    }

    #[test]
    #[should_panic(expected = "a sign test over 1001 rounds")]
    fn the_sign_test_refuses_a_pool_past_its_range() {
        upper_tail(MAX_TAIL_ROUNDS + 1, 0);
    }

    /// Rounds of the render row `render/x`: base's frame thread 1,000,000 over 100 frames
    /// (10,000 a frame), and head's off-thread growth over the span `growth[i]` percent of it
    /// in round i.
    fn growth_rounds(growth: &[f64]) -> Vec<Round> {
        growth
            .iter()
            .map(|&pct| {
                let span = |off: u64| {
                    let mut r = run("render/x", 1_000_000, 50);
                    r.span_thread_instructions = 1_000_000;
                    r.span_process_instructions = 1_000_000 + off;
                    r
                };
                let base_off = 500_000;
                let added = (1_000_000.0 * pct / 100.0) as i64;
                Round {
                    base: vec![span(base_off)],
                    head: vec![span((base_off as i64 + added) as u64)],
                }
            })
            .collect()
    }

    #[test]
    fn the_pooled_off_thread_rule_counts_the_rounds_above_the_bar() {
        // A 1 % bar; 12 of 18 rounds at +3 %, 6 at -40 %: not enough rounds above it (13 at
        // the gate's 5 %).
        let mut growth = vec![3.0; 12];
        growth.extend([-40.0; 6]);
        let row = &compare(&growth_rounds(&growth), LIMITS, Stage::PooledOffThread).unwrap()[0];
        assert_eq!(
            (row.off_thread_above, row.off_thread_needed),
            (12, 13),
            "{row:?}"
        );
        assert!(!row.fails(), "{row:?}");
        assert!(
            row.off_thread_change > row.off_thread_bar,
            "its median is over the bar"
        );
        // One round more above the bar fails it, on off-thread work alone.
        growth[12] = 3.0;
        let row = &compare(&growth_rounds(&growth), LIMITS, Stage::PooledOffThread).unwrap()[0];
        assert_eq!(row.off_thread_above, 13);
        assert_eq!(row.verdict.label(), "FAIL off-thread");
        // A growth on the bar is not above it.
        let on = &compare(&growth_rounds(&[1.0; 18]), LIMITS, Stage::PooledOffThread).unwrap()[0];
        assert_eq!(on.off_thread_above, 0, "{on:?}");
        // The pool judges nothing else: a row twice as slow on its frame thread passes it.
        let mut slow = growth_rounds(&[0.0; 18]);
        for round in &mut slow {
            round.head[0].thread_instructions *= 2;
            round.head[0].allocs += 1_000;
        }
        assert!(!compare(&slow, LIMITS, Stage::PooledOffThread).unwrap()[0].fails());
        let text = report(
            &compare(&growth_rounds(&growth), LIMITS, Stage::PooledOffThread).unwrap(),
            LIMITS,
            18,
            Stage::PooledOffThread,
        );
        assert!(
            text.contains(
                "note: render/x: 13 of 18 rounds read an off-thread growth above its bar (+1.000 \
                 %); the rule fails it at 13 (a one-sided sign test at 5.00 %)"
            ),
            "{text}"
        );
        assert!(
            text.contains("result: FAIL (1 of 1 workloads): render/x (off-thread)"),
            "{text}"
        );
    }

    #[test]
    fn a_render_rows_off_thread_bar_is_the_limit_in_every_stage() {
        // F-333's case, a real cost under the allowance F-192 gave one median: +1.3 % on a row of
        // 10,000 instructions a frame (F-192's 3,032 would have been 30 %). Comparison 1 flags
        // it and the pool counts every round above the limit.
        let rounds = growth_rounds(&[1.3; 18]);
        let first = &compare(&rounds, LIMITS, Stage::First).unwrap()[0];
        assert!((first.off_thread_bar - 0.01).abs() < 1e-12, "{first:?}");
        assert_eq!(first.verdict.label(), "FAIL off-thread");
        let pooled = &compare(&rounds, LIMITS, Stage::PooledOffThread).unwrap()[0];
        assert!((pooled.off_thread_bar - 0.01).abs() < 1e-12, "{pooled:?}");
        assert_eq!(pooled.off_thread_above, 18, "{pooled:?}");
        assert_eq!(pooled.verdict.label(), "FAIL off-thread");
        // A head at the limit passes the pool, however wide the noise around it.
        let mut noisy = vec![1.0 + 15.0; 9];
        noisy.extend([1.0 - 15.0; 9]);
        let row = &compare(&growth_rounds(&noisy), LIMITS, Stage::PooledOffThread).unwrap()[0];
        assert_eq!(row.off_thread_above, 9, "{row:?}");
        assert!(!row.fails(), "{row:?}");
    }

    #[test]
    fn comparison_2_leaves_a_render_rows_off_thread_work_to_the_pool() {
        let rounds = growth_rounds(&[20.0; 6]);
        assert_eq!(
            compare(&rounds, LIMITS, Stage::First).unwrap()[0]
                .verdict
                .label(),
            "FAIL off-thread"
        );
        let second = &compare(&rounds, LIMITS, Stage::Second).unwrap()[0];
        assert!(!second.fails(), "{second:?}");
        assert!(
            (second.off_thread_change - 0.2).abs() < 1e-12,
            "still read: {second:?}"
        );
        // A host row's off-thread work is judged on comparison 2's own rounds, as before.
        assert_eq!(
            compare(&as_host(rounds), LIMITS, Stage::Second).unwrap()[0]
                .verdict
                .label(),
            "FAIL off-thread"
        );
    }

    /// `rounds` of `render/x` as the host row `host/x`, its off-thread work the same.
    fn as_host(mut rounds: Vec<Round>) -> Vec<Round> {
        for round in &mut rounds {
            for side in [&mut round.base, &mut round.head] {
                side[0].workload = "host/x".to_owned();
                side[0].process_instructions = side[0].span_process_instructions
                    - side[0].span_thread_instructions
                    + side[0].thread_instructions;
            }
        }
        rounds
    }

    #[test]
    fn the_pooled_off_thread_stage_counts_render_rows_alone() {
        // 10 of 18 rounds at +3 % and 8 at -40 %: the median is +3 %, the count 10 of 13.
        let mut growth = vec![3.0; 10];
        growth.extend([-40.0; 8]);
        let render = &compare(&growth_rounds(&growth), LIMITS, Stage::PooledOffThread).unwrap()[0];
        assert_eq!(render.off_thread_above, 10, "{render:?}");
        assert!(!render.fails(), "{render:?}");
        // A host row handed to the stage keeps its median rule, and the report notes no count
        // for it.
        let rows = compare(
            &as_host(growth_rounds(&growth)),
            LIMITS,
            Stage::PooledOffThread,
        )
        .unwrap();
        assert_eq!(rows[0].verdict.label(), "FAIL off-thread", "{:?}", rows[0]);
        let text = report(&rows, LIMITS, 18, Stage::PooledOffThread);
        assert!(!text.contains("rounds read an off-thread growth"), "{text}");
    }

    /// `render/band_tick_busy` in the motion gallery's timing check of 2026-11-28 06:47 UTC
    /// (base 2242dbcf, head 6e3da752: a kui-proofs-only diff, so the bench's inputs were the
    /// same): comparison 1's 6 rounds and comparison 2's 12, 240 frames each, as (base frame
    /// thread, base span thread, base span process, head frame thread, head span thread, head
    /// span process).
    const GALLERY_BAND_TICK_BUSY: [(u64, u64, u64, u64, u64, u64); 18] = [
        (
            64_405_241,
            68_360_227,
            160_050_608,
            64_649_347,
            68_764_691,
            165_973_255,
        ),
        (
            64_642_325,
            68_539_249,
            163_908_690,
            65_537_007,
            69_408_458,
            160_699_029,
        ),
        (
            64_291_110,
            68_170_217,
            168_423_733,
            64_680_219,
            68_417_218,
            170_773_340,
        ),
        (
            63_955_132,
            67_848_211,
            162_867_578,
            65_204_730,
            69_093_567,
            164_935_852,
        ),
        (
            65_519_404,
            69_416_361,
            164_994_186,
            64_699_860,
            68_612_563,
            165_270_518,
        ),
        (
            64_350_409,
            68_259_005,
            160_543_922,
            64_434_983,
            68_360_756,
            157_189_093,
        ),
        (
            63_089_484,
            67_058_190,
            156_984_443,
            63_188_308,
            67_139_260,
            157_312_901,
        ),
        (
            62_823_291,
            66_782_024,
            156_727_870,
            63_195_405,
            67_150_320,
            157_566_664,
        ),
        (
            63_109_789,
            67_046_311,
            157_515_207,
            63_946_591,
            67_986_277,
            160_710_959,
        ),
        (
            63_589_109,
            67_717_755,
            158_766_928,
            63_742_415,
            67_750_058,
            160_312_706,
        ),
        (
            63_823_997,
            67_876_348,
            161_650_027,
            63_973_254,
            68_035_126,
            161_171_670,
        ),
        (
            63_567_030,
            67_656_709,
            154_843_991,
            63_573_995,
            67_581_606,
            166_569_019,
        ),
        (
            63_549_152,
            67_570_113,
            156_774_793,
            63_449_619,
            67_487_128,
            150_230_577,
        ),
        (
            63_026_343,
            67_147_666,
            153_726_538,
            63_613_439,
            67_723_332,
            157_299_482,
        ),
        (
            63_645_128,
            67_668_554,
            159_772_936,
            63_363_477,
            67_405_113,
            148_712_798,
        ),
        (
            63_776_375,
            67_835_928,
            156_208_071,
            63_466_439,
            67_535_918,
            161_043_828,
        ),
        (
            63_433_896,
            67_532_415,
            159_766_137,
            62_768_518,
            66_856_624,
            159_934_868,
        ),
        (
            63_168_560,
            67_292_504,
            154_523_952,
            62_867_419,
            66_909_228,
            158_754_455,
        ),
    ];

    fn gallery_rounds() -> Vec<Round> {
        let side = |thread: u64, span_thread: u64, span_process: u64| WorkloadRun {
            workload: "render/band_tick_busy".to_owned(),
            frames: 240,
            published: 240,
            advisory: false,
            process_instructions: thread,
            thread_instructions: thread,
            process_cycles: 1,
            thread_cycles: 1,
            allocs: 16_065,
            alloc_bytes: 3_809_090,
            wall_ns: 1,
            span_process_instructions: span_process,
            span_thread_instructions: span_thread,
        };
        GALLERY_BAND_TICK_BUSY
            .iter()
            .map(|&(bt, bst, bsp, ht, hst, hsp)| Round {
                base: vec![side(bt, bst, bsp)],
                head: vec![side(ht, hst, hsp)],
            })
            .collect()
    }

    #[test]
    fn the_gallerys_chance_refusal_passes_the_pooled_off_thread_rule() {
        let limits = LIMITS;
        let rounds = gallery_rounds();
        // As the train read it: comparison 1 flags the row's off-thread work (+1.478 %, then
        // against a +1.130 % bar, now against the 1 % limit; its floor too, +0.750 %, which the
        // floor pool left unmeasured), and comparison 2's own 12 rounds, read the old way, broke
        // the rule again (+1.857 %).
        let first = &compare(&rounds[..6], limits, Stage::First).unwrap()[0];
        assert!(
            (first.off_thread_change * 100.0 - 1.478).abs() < 0.001,
            "{first:?}"
        );
        assert_eq!(first.verdict.label(), "FAIL instructions+off-thread");
        let second_alone = &compare(&rounds[6..], limits, Stage::First).unwrap()[0];
        assert!((second_alone.off_thread_change * 100.0 - 1.857).abs() < 0.001);
        assert!(second_alone.verdict.off_thread);
        // The pool's median, +1.51 %, is over the bar too: pooling alone would refuse it.
        let pooled = &compare(&rounds, limits, Stage::PooledOffThread).unwrap()[0];
        assert!(
            (pooled.off_thread_change * 100.0 - 1.513).abs() < 0.001,
            "{pooled:?}"
        );
        assert!(pooled.off_thread_change > pooled.off_thread_bar);
        // Only 11 of the 18 rounds read a growth above the limit, where the rule needs 13 (the
        // gate now pools 30 rounds, and needs 20; the gallery's comparison recorded 18).
        assert_eq!(
            (pooled.off_thread_above, pooled.off_thread_needed),
            (11, 13)
        );
        assert!(!pooled.fails(), "{pooled:?}");
        // A planted +12 % of the frame thread on every head round (about 31,800 instructions a
        // frame, every round's span) is refused: 17 of the 18 rounds read above the limit.
        let mut planted = rounds;
        for round in &mut planted {
            let head = &mut round.head[0];
            head.span_process_instructions += head.thread_instructions * 12 / 100;
        }
        let row = &compare(&planted, limits, Stage::PooledOffThread).unwrap()[0];
        assert_eq!(
            (row.off_thread_above, row.verdict.label().as_str()),
            (17, "FAIL off-thread")
        );
    }

    #[test]
    fn rounds_recorded_before_the_span_still_load() {
        let json = r#"{"workload":"render/x","frames":1,"process_instructions":5,"thread_instructions":4,"process_cycles":1,"thread_cycles":1,"allocs":0,"alloc_bytes":0,"wall_ns":1}"#;
        let run: WorkloadRun = serde_json::from_str(json).unwrap();
        assert_eq!(
            (run.span_process_instructions, run.span_thread_instructions),
            (0, 0)
        );
        assert!(!run.has_span());
    }

    #[test]
    fn select_keeps_the_named_workloads_in_order() {
        let rounds = vec![round(&[(1, 1), (2, 2), (3, 3)], &[(1, 1), (2, 2), (3, 3)]); 2];
        let kept = select(&rounds, &["w2".to_owned(), "w0".to_owned()]);
        let names: Vec<&str> = kept[1].head.iter().map(|r| r.workload.as_str()).collect();
        assert_eq!(names, ["w0", "w2"]);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn failing_lists_each_broken_rule_and_describe_groups_them() {
        let both = vec![round(&[(1_000_000, 50), (1, 1)], &[(2_000_000, 1_000), (1, 1)]); 3];
        let rows = compare(&both, LIMITS, Stage::First).unwrap();
        let pairs = failing(&rows);
        assert_eq!(
            pairs,
            [
                ("w0".to_owned(), Rule::Instructions),
                ("w0".to_owned(), Rule::Allocations),
                ("w0".to_owned(), Rule::Bytes)
            ]
        );
        assert_eq!(describe(&pairs), "w0 (instructions+allocations+bytes)");
    }
}
