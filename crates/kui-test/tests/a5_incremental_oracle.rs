//! KUI v2 A5: the randomized incremental-against-fresh oracle on T0.
//!
//! GPUI's `randomized_element_tree_matches_full_render` in kui's terms
//! (`design.md` §2 rule 8): random operation sequences over a representative
//! tree, and after every operation the incremental frame must equal a fresh
//! build of the same state. "Fresh" is a new harness built from the model
//! with every kui cache bypassed (`kui::incremental_oracle`), the scroll
//! offset and pointer position copied in, and one forced full frame; the
//! frames compare as display lists plus layout rects (see `a5_support`).
//!
//! On odd seeds the recompute-on-hit checks are on as well, so a stale layout
//! owner, shape cache, `Memo<V>` skip or boundary replay panics at the hit.
//! On even seeds they are off: a check repairs what it recomputes, which
//! could hide a stale placement from the plain frame comparison.
//!
//! Knobs: `KUI_A5_SEEDS=<n>` runs seeds `1..=n` (default 6),
//! `KUI_A5_SEED=<s>` runs one seed, `KUI_A5_STEPS=<n>` sets the operations per
//! seed (default 40), `KUI_A5_CHECKS=0|1` forces the checks off or on, and
//! `KUI_A5_SIDEBAR=1` adds the sidebar-width changes that trigger F-9 (left
//! out by default; `a5_f9_reproducer.rs` holds the case). A failure prints
//! the seed, the step, the operations so far and a minimal diff of the two
//! frames. Known failures in long runs: F-9 (seed 46) and, with the sidebar
//! changes on, F-10 (`a5_f10_reproducer.rs`).

mod a5_support;

use std::fmt::Write as _;
use std::time::Instant;

use a5_support::{
    CanonicalFrame, Incremental, Model, Op, Rng, canonical_frame, diff_frames, fresh_frame,
    scroll_offset, scroll_rect,
};
use kui::incremental_oracle;

const DEFAULT_SEEDS: u64 = 6;
const DEFAULT_STEPS: usize = 40;

fn env_number(name: &str) -> Option<u64> {
    let value = std::env::var(name).ok()?;
    Some(
        value
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{name}={value:?} is not a number")),
    )
}

/// Prints where the oracle was if the step it guards panics (a
/// recompute-on-hit check fires inside kui, far from the seed and step).
struct StepContext<'a> {
    seed: u64,
    step: usize,
    ops: &'a [Op],
}

impl Drop for StepContext<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", failure_context(self.seed, self.step, self.ops));
        }
    }
}

fn failure_context(seed: u64, step: usize, ops: &[Op]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "A5 oracle: seed {seed}, step {step} (replay: KUI_A5_SEED={seed} KUI_A5_STEPS={step}, \
         plus the KUI_A5_CHECKS and KUI_A5_SIDEBAR of this run)"
    );
    let _ = writeln!(out, "operations:");
    for (index, op) in ops.iter().enumerate() {
        let _ = writeln!(out, "  {:3} {op:?}", index + 1);
    }
    out
}

struct SeedReport {
    steps: usize,
    checks: bool,
}

fn compare(incremental: &mut Incremental, seed: u64, step: usize, ops: &[Op]) {
    let _context = StepContext { seed, step, ops };
    let actual: CanonicalFrame = canonical_frame(&mut incremental.harness);
    let scroll = scroll_offset(&mut incremental.harness);
    let expected = fresh_frame(&incremental.model, scroll, incremental.pointer);
    if let Some(diff) = diff_frames(&actual, &expected) {
        panic!(
            "{}the incremental frame differs from a fresh build of the same state:\n{}",
            failure_context(seed, step, ops),
            diff.summary
        );
    }
}

fn run_seed(seed: u64, steps: usize, checks: bool, with_sidebar: bool) -> SeedReport {
    incremental_oracle::set_recompute_on_hit(checks);
    let mut rng = Rng::new(seed);
    let model = Model::initial(&mut rng);
    let mut incremental = Incremental::new(model);
    let mut ops = Vec::with_capacity(steps);
    compare(&mut incremental, seed, 0, &ops);
    for step in 1..=steps {
        let area = scroll_rect(&mut incremental.harness);
        let op = Op::random(&incremental.model, area, with_sidebar, &mut rng);
        ops.push(op.clone());
        {
            let _context = StepContext {
                seed,
                step,
                ops: &ops,
            };
            incremental.apply(&op);
        }
        compare(&mut incremental, seed, step, &ops);
    }
    incremental_oracle::set_recompute_on_hit(false);
    SeedReport { steps, checks }
}

#[test]
fn incremental_frames_match_a_fresh_build_after_every_operation() {
    let seeds: Vec<u64> = match env_number("KUI_A5_SEED") {
        Some(seed) => vec![seed],
        None => (1..=env_number("KUI_A5_SEEDS").unwrap_or(DEFAULT_SEEDS)).collect(),
    };
    let steps = env_number("KUI_A5_STEPS").map_or(DEFAULT_STEPS, |steps| steps as usize);
    let forced_checks = env_number("KUI_A5_CHECKS").map(|checks| checks != 0);
    let with_sidebar = env_number("KUI_A5_SIDEBAR").is_some_and(|on| on != 0);

    incremental_oracle::reset_checked_hits();
    let started = Instant::now();
    let mut total_steps = 0;
    for &seed in &seeds {
        let checks = forced_checks.unwrap_or(seed % 2 == 1);
        let seed_started = Instant::now();
        let report = run_seed(seed, steps, checks, with_sidebar);
        total_steps += report.steps;
        eprintln!(
            "[a5] seed {seed}: {} operations, recompute-on-hit {}, {:.2?}",
            report.steps,
            if report.checks { "on" } else { "off" },
            seed_started.elapsed(),
        );
    }
    let checked = incremental_oracle::checked_hits();
    eprintln!(
        "[a5] {} seeds, {total_steps} operations, every frame equal to a fresh build, {:.2?}; \
         hits recomputed: layout {}, shape {}, memo {}, boundary replay {}",
        seeds.len(),
        started.elapsed(),
        checked.layout,
        checked.shape,
        checked.memo,
        checked.boundary_replay,
    );
}
