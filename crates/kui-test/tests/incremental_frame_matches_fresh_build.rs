//! The randomized incremental-against-fresh oracle on T0 (KUI v2 A5).
//!
//! GPUI's `randomized_element_tree_matches_full_render` in kui's terms
//! (`design.md` §2 rule 8): random operation sequences over a representative
//! tree, and after every operation the incremental frames must equal a fresh
//! build of the same state. "Fresh" is a new harness built from the model
//! with every kui cache bypassed (`kui::incremental_oracle`), the scroll
//! offset and pointer position copied in; the frames compare as display
//! lists plus layout rects (see `incremental_oracle_support`).
//!
//! Which frames: for an operation that starts no animation and arms no timer
//! (a write, a structural edit, a resize, show/hide), the one frame that
//! applies it must already equal the fresh build and leave no work behind,
//! because an idle window presents that frame and nothing after it. The one
//! exception is a stationary pointer: when the operation moves a different
//! element under it, that element's hover reaction may come in later frames
//! (a scrollbar fades in), so that frame may leave work and differ from the
//! fresh build inside the rects of the elements that lost or gained hover,
//! and nowhere else (`incremental_oracle_support::FirstFrame`); those frames
//! are counted. Every
//! operation, those included, is also compared once it settles (timers
//! fired), which is what a wheel scroll, a pointer move and a theme switch
//! are compared on. Every frame the harnesses render also has its damage
//! checked: the damage the compositor computes for it must cover every
//! primitive it draws differently from the frame before.
//!
//! Every seed drives two incremental harnesses through the same operations:
//! a plain one, and one with the recompute-on-hit checks on, so a stale
//! layout-owner entry, shape-cache entry, `Memo<V>` skip or boundary replay
//! panics at the hit. The plain one gives the full-strength comparison: a
//! check repairs what it recomputes (the layout check lays the subtree out
//! again), which could hide a stale placement from the frames.
//!
//! Knobs: `KUI_A5_SEEDS=<n>` runs seeds `1..=n` (default 6),
//! `KUI_A5_SEED=<s>` runs one seed, `KUI_A5_STEPS=<n>` sets the operations per
//! seed (default 40), `KUI_A5_CHECKS=0|1` drives only the plain or only the
//! checked harness, and `KUI_A5_SIDEBAR=1` adds the sidebar-width changes
//! that trigger F-9 (left out by default;
//! `layout_spare_entry_hit_keeps_stale_placement.rs` holds the case). A
//! failure prints the seed, the step, the side, the operations so far, the
//! command that replays it, and a minimal diff of the frames. Known failures
//! in long runs (`KUI_A5_SEEDS=120`), both on the plain harness: F-9 at
//! seed 46, and at most seeds once `KUI_A5_SIDEBAR=1` is set; F-10 at seed 93
//! (`scrollbar_hover_survives_scrollbar_removal.rs`).

mod incremental_oracle_support;

use std::fmt::Write as _;
use std::time::Instant;

use incremental_oracle_support::{FreshFrames, Incremental, Model, Op, Rng, scroll_rect};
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

/// The knobs of one run.
#[derive(Clone, Copy)]
struct Run {
    steps: usize,
    /// `Some` when `KUI_A5_CHECKS` restricts the run to one side.
    only_checks: Option<bool>,
    with_sidebar: bool,
}

impl Run {
    fn sides(self) -> Vec<bool> {
        match self.only_checks {
            Some(checks) => vec![checks],
            None => vec![false, true],
        }
    }

    /// The command that replays `seed` up to `step` with this run's knobs.
    fn replay(self, seed: u64, step: usize) -> String {
        let mut command = format!("KUI_A5_SEED={seed} KUI_A5_STEPS={step}");
        if let Some(checks) = self.only_checks {
            let _ = write!(command, " KUI_A5_CHECKS={}", u8::from(checks));
        }
        let _ = write!(
            command,
            " KUI_A5_SIDEBAR={} cargo test -p kui-test --test incremental_frame_matches_fresh_build",
            u8::from(self.with_sidebar)
        );
        command
    }
}

/// Prints where the oracle was if the step it guards panics (a
/// recompute-on-hit check or the damage check fires inside a pump, far from
/// the seed and step).
struct StepContext<'a> {
    run: Run,
    seed: u64,
    step: usize,
    ops: &'a [Op],
}

impl Drop for StepContext<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "{}",
                failure_context(self.run, self.seed, self.step, self.ops)
            );
        }
    }
}

fn failure_context(run: Run, seed: u64, step: usize, ops: &[Op]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "A5 oracle: seed {seed}, step {step}\nreplay: {}",
        run.replay(seed, step)
    );
    let _ = writeln!(out, "operations:");
    for (index, op) in ops.iter().enumerate() {
        let _ = writeln!(out, "  {:3} {op:?}", index + 1);
    }
    out
}

#[derive(Default)]
struct Totals {
    operations: u64,
    first_frames: u64,
    frames: u64,
    damage_checked: u64,
    moved_replays: u64,
    first: incremental_oracle_support::FirstFrameCounts,
}

fn compare(incremental: &mut Incremental, run: Run, seed: u64, step: usize, ops: &[Op]) -> u64 {
    let _context = StepContext {
        run,
        seed,
        step,
        ops,
    };
    let mut fresh = FreshFrames::new();
    let mut first_frames = 0;
    for side in 0..incremental.sides.len() {
        first_frames += u64::from(incremental.sides[side].first.is_some());
        if let Some(problems) = incremental.mismatch(side, &mut fresh) {
            panic!(
                "{}side: {}\n{problems}",
                failure_context(run, seed, step, ops),
                incremental.sides[side].label(),
            );
        }
    }
    first_frames
}

fn run_seed(seed: u64, run: Run, totals: &mut Totals) {
    let mut rng = Rng::new(seed);
    let model = Model::initial(&mut rng);
    let mut incremental = Incremental::new(model, &run.sides());
    let mut ops = Vec::with_capacity(run.steps);
    compare(&mut incremental, run, seed, 0, &ops);
    for step in 1..=run.steps {
        let area = scroll_rect(&mut incremental.sides[0].driven.harness);
        let op = Op::random(&incremental.model, area, run.with_sidebar, &mut rng);
        ops.push(op.clone());
        {
            let _context = StepContext {
                run,
                seed,
                step,
                ops: &ops,
            };
            incremental.apply(&op);
        }
        totals.first_frames += compare(&mut incremental, run, seed, step, &ops);
        totals.operations += 1;
    }
    for side in &incremental.sides {
        totals.frames += side.driven.frames;
        totals.damage_checked += side.driven.damage_checked;
        totals.moved_replays += side.driven.moved_replays;
        totals.first.frames += side.first_counts.frames;
        totals.first.hover_moved += side.first_counts.hover_moved;
        totals.first.hover_late += side.first_counts.hover_late;
        totals.first.redundant_next_frames += side.first_counts.redundant_next_frames;
    }
}

#[test]
fn incremental_frames_match_a_fresh_build_after_every_operation() {
    let seeds: Vec<u64> = match env_number("KUI_A5_SEED") {
        Some(seed) => vec![seed],
        None => (1..=env_number("KUI_A5_SEEDS").unwrap_or(DEFAULT_SEEDS)).collect(),
    };
    let run = Run {
        steps: env_number("KUI_A5_STEPS").map_or(DEFAULT_STEPS, |steps| steps as usize),
        only_checks: env_number("KUI_A5_CHECKS").map(|checks| checks != 0),
        with_sidebar: env_number("KUI_A5_SIDEBAR").is_some_and(|on| on != 0),
    };
    let sides = match run.only_checks {
        None => "plain and checked",
        Some(false) => "plain only",
        Some(true) => "checked only",
    };

    incremental_oracle::reset_checked_hits();
    let started = Instant::now();
    let mut totals = Totals::default();
    for &seed in &seeds {
        let seed_started = Instant::now();
        let before = totals.operations;
        run_seed(seed, run, &mut totals);
        eprintln!(
            "[a5] seed {seed}: {} operations compared ({sides}), {:.2?}",
            totals.operations - before,
            seed_started.elapsed(),
        );
    }
    let checked = incremental_oracle::checked_hits();
    eprintln!(
        "[a5] {} seeds, {} operations ({sides}{}): after every operation the settled frame, and \
         for {} side-operations the frame that applied it, equal a fresh build; {:.2?}",
        seeds.len(),
        totals.operations,
        if run.with_sidebar {
            ", sidebar-width changes on"
        } else {
            ""
        },
        totals.first_frames,
        started.elapsed(),
    );
    eprintln!(
        "[a5] damage: {} frames rendered, {} changed primitives each covered by its frame's \
         damage; {} boundary slices replayed with a translate-only delta",
        totals.frames, totals.damage_checked, totals.moved_replays,
    );
    eprintln!(
        "[a5] frames that applied a one-frame operation: {}; hover moved under the still pointer \
         in {}, and in {} of those the hover reaction came after the frame (it differed from the \
         fresh build inside the hover rects only); {} left work whose next frame drew the same \
         frame again",
        totals.first.frames,
        totals.first.hover_moved,
        totals.first.hover_late,
        totals.first.redundant_next_frames,
    );
    eprintln!(
        "[a5] hits recomputed: layout {}, shape {}, memo {}, boundary replay {} (moved by a \
         delta {}, under a narrower clip {})",
        checked.layout,
        checked.shape,
        checked.memo,
        checked.boundary_replay,
        checked.boundary_replay_moved,
        checked.boundary_replay_clipped,
    );
}
