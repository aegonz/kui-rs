//! The incremental oracle: incremental equals fresh, and forty-five
//! planted bugs (on the table, the edges, layout and text, the `Shared`
//! store compare, the hit index, the reconcile's rebind, the memos, the
//! painter and the pop-ups) and the alternating control are caught by the
//! checks they break; the two edge bugs also by a behaviour check, with the edge check
//! off, and a memo kept as equal when it is not also by the recheck. Each
//! layout, store, reconcile and memo bug is hunted by the check named, the
//! others it may trip first ignored. Each paint bug is caught by the
//! drawing-side checks it breaks, and a dropped edge by the Paint
//! recheck alone (F-163). The hit index's three order bugs need
//! overlapping siblings, which the oracle's rows and columns never have (a
//! missing shift also breaks the next extension, which panics): kui-core's
//! own tests catch them.

use kui_app::testing::incremental::portals::{Arm, arm_spec};
use kui_app::testing::incremental::{self, Check, Failure, Run};
use kui_core::cells::{Local, StoreMutant};
use kui_core::node::Mutant;
use kui_core::overlay::{Anchor, Dismiss, Edge, Focus, Motion};
use kui_core::phase::{
    Action, Config, EdgeMutant, HitMutant, LayoutMutant, Marks, MemoMutant, PAINT, PaintMutant,
    Phases, PopupMutant, ReconcileMutant,
};
use kui_widgets::feel::PopupMetrics;
use kui_widgets::{Dismissed, Popup};

#[test]
fn incremental_equals_fresh_over_the_suite() {
    passes_and_covers(Run::SUITE.from_env(), |_| {});
}

#[test]
#[ignore = "10^5 ops; run: cargo test -p kui-app --release --test incremental -- --ignored"]
fn incremental_equals_fresh_over_a_long_run() {
    passes_and_covers(Run::LONG.from_env(), |_| {});
}

/// The suite with the memos' recheck off, as a window runs them.
#[test]
fn incremental_equals_fresh_over_the_suite_without_the_recheck() {
    passes_and_covers(Run::SUITE.from_env(), |phases| {
        phases.set_recheck_memos(false);
    });
}

#[test]
#[ignore = "10^5 ops; run: cargo test -p kui-app --release --test incremental -- --ignored"]
fn incremental_equals_fresh_over_a_long_run_without_the_recheck() {
    passes_and_covers(Run::LONG.from_env(), |phases| {
        phases.set_recheck_memos(false);
    });
}

/// The suite's draws with pop-ups among them: owners naming portals, the
/// pop-ups their contents and panes declare, and the panes' own states.
#[test]
fn incremental_equals_fresh_with_pop_ups() {
    pop_ups_pass_and_cover(Run::PORTALS.from_env(), |_| {});
}

/// The pop-ups' run with the memos' recheck off, as a window runs them.
#[test]
fn incremental_equals_fresh_with_pop_ups_without_the_recheck() {
    pop_ups_pass_and_cover(Run::PORTALS.from_env(), |phases| {
        phases.set_recheck_memos(false);
    });
}

/// The pop-ups' runs from five seeds of their own: each passes, and the
/// fresh comparisons a replay's focus put off ([`Run::PORTALS`]'s skip)
/// leave at least 80 % of those due made at once over the five, a floor
/// set before any run was read; some are put off, so the skip is run.
/// Each seed's share is printed. The fifth, 10, was added as the one run
/// that gave the focus back to a return target followed back past a pop-up
/// on its way out.
#[test]
fn the_fresh_check_runs_four_in_five_times_with_pop_ups_taking_the_focus() {
    let seeds = [
        0x4b55_495f_4643_5331,
        0x4b55_495f_4643_5332,
        0x4b55_495f_4643_5333,
        0x4b55_495f_4643_5334,
        10,
    ];
    let (mut made, mut skipped, mut arms) = (0, 0, [0; 2]);
    for seed in seeds {
        let run = Run {
            seed,
            ops: 5_000,
            ..Run::PORTALS
        };
        let summary = incremental::check(&run).unwrap_or_else(|failure| panic!("{failure}"));
        let cover = summary.portals;
        println!(
            "seed {seed:#x}: {} fresh checks made, {} put off; {} popovers, {} sheets opened",
            summary.fresh, cover.fresh_skipped, cover.arms[0], cover.arms[1]
        );
        made += summary.fresh;
        skipped += cover.fresh_skipped;
        arms[0] += cover.arms[0];
        arms[1] += cover.arms[1];
    }
    println!("in all: {made} made, {skipped} put off; arms {arms:?}");
    assert!(arms[0] > 0 && arms[1] > 0, "no arm opened: {arms:?}");
    assert!(skipped > 0, "no fresh check put off: the skip never ran");
    assert_fresh_floor(made, skipped);
}

/// At least 80 % of the fresh checks due were made at once, and some were.
fn assert_fresh_floor(made: u64, skipped: u64) {
    assert!(
        made > 0 && made * 5 >= (made + skipped) * 4,
        "{made} fresh checks made of {} due: under 80 %",
        made + skipped
    );
}

/// The oracle's arms are the widgets' presets: a change to a preset's
/// rules fails here until the arm follows it (and its model with it).
#[test]
fn the_pop_up_arms_are_the_widgets_presets() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = phases.lease().insert_state(|cx| Shut { at: cx.local(0) });
    let on = Action::<Shut, (), Dismissed>::on(st, shut);
    let none = PopupMetrics::NONE;
    let still = [Motion::NONE; 2];
    for edge in [Edge::Top, Edge::BottomRight, Edge::Center] {
        let anchor = Anchor::Window(edge);
        assert_eq!(
            arm_spec(Arm::Popover, anchor, still),
            Popup::popover(anchor, on).spec_under(&none),
            "the popover at {edge:?}"
        );
    }
    assert_eq!(
        arm_spec(Arm::Sheet, Anchor::Window(Edge::Center), still),
        Popup::sheet(on).spec_under(&none),
        "the sheet"
    );
    // The model reads an arm's focus rules from the arm, not its spec.
    for arm in [Arm::Generic, Arm::Popover, Arm::Sheet] {
        let spec = arm_spec(arm, Anchor::Window(Edge::Center), still);
        assert_eq!(arm.focus(), spec.focus, "{arm:?}'s focus");
        assert_eq!(arm.takes_focus(), spec.focus == Focus::Into, "{arm:?}");
        let out = spec.dismiss.contains(Dismiss::FOCUS_OUT);
        assert_eq!(arm.focus_out(), out, "{arm:?}'s close on the focus out");
    }
}

kui_core::state! {
    struct Shut { at: Local<u8> }
}

fn shut(_: &mut Shut, _: &mut Marks) {}

#[test]
#[ignore = "10^5 ops; run: cargo test -p kui-app --release --test incremental -- --ignored"]
fn incremental_equals_fresh_with_pop_ups_over_a_long_run() {
    let run = Run {
        ops: 100_000,
        ..Run::PORTALS
    };
    pop_ups_pass_and_cover(run.from_env(), |_| {});
}

/// A pop-ups' run passes with `plant` applied, its pop-up ops came up,
/// and so did the pop-up cases: each reason a pop-up is owed, each way it
/// closes, both nestings, an orphan, a stale owner flag, an owner's Build
/// with it over an emptied table, fresh checks with pop-ups open, and
/// enters, whole and cut short by a close. The suite's own cases are its
/// runs' to cover.
fn pop_ups_pass_and_cover(run: Run, plant: impl FnOnce(&mut Phases)) {
    let summary =
        incremental::check_with(&run, plant).unwrap_or_else(|failure| panic!("{failure}"));
    println!("{summary:?}");
    assert_eq!(summary.ops, run.ops);
    for kind in ["portal", "owned"] {
        assert!(
            summary.by_kind.get(kind).is_some_and(|n| *n > 0),
            "no {kind}: {summary:?}"
        );
    }
    let cover = summary.portals;
    let counts = [
        ("an open", cover.opens),
        ("a remount", cover.remounts),
        ("a latch", cover.latches),
        ("a closing fade", cover.closing),
        ("an exiting fade", cover.exiting),
        ("an eviction", cover.evictions),
        ("an owe on a resize", cover.owed[0]),
        ("an owe for a gone anchor", cover.owed[1]),
        ("an owe under a modal", cover.owed[2]),
        ("a pop-up in a content", cover.nested[0]),
        ("a pop-up in a pane", cover.nested[1]),
        ("an orphan", cover.orphans),
        ("a stale owner flag", cover.stale_flags),
        ("a flagged owner's Build over no pop-up", cover.empty_builds),
        ("a fresh check with pop-ups open", cover.fresh_open),
        ("an owned write", cover.owned_writes),
        ("an open beside an exit", cover.beside_exit),
        ("a hosted pop-up closed with its host", cover.hosted_closes),
        ("a close of the focus's pop-up with no exit", cover.at_once),
        ("a return target only asked for", cover.asked_targets),
        ("a return target in a closing pop-up", cover.handed_on),
        ("a remount for a host's new tier", cover.hosted_remounts[0]),
        (
            "a remount under a host mounted again",
            cover.hosted_remounts[1],
        ),
        ("an enter", cover.enters),
        ("a frame mid-enter", cover.enter_frames),
        ("an exit cut into an enter", cover.cut_enters),
        ("a motion ended where it showed its end", cover.early_ends),
        ("a popover", cover.arms[0]),
        ("a sheet", cover.arms[1]),
        ("an owe for the focus gone out", cover.owed[3]),
        ("a focus into a pop-up", cover.focus_moves[0]),
        ("a focus from one pop-up to another", cover.focus_moves[1]),
        ("a focus to none", cover.focus_moves[2]),
        ("a restore asked", cover.restores[0]),
        ("a restore landed", cover.restores[1]),
        (
            "a restore past the modal closing",
            cover.restores_past_modal,
        ),
        ("a return target chased past a closing pop-up", cover.chased),
        ("an ask the modal trap refused", cover.trapped),
        ("a focus a modal's mount cleared", cover.modal_clears),
        ("a closing pop-up's focus retired", cover.retires),
        ("a focus gone with its pop-up", cover.dropped),
    ];
    for (case, count) in counts {
        assert!(count > 0, "no {case}: {cover:?}");
    }
    assert!(
        cover.sets_compared < cover.fresh_open,
        "the pop-up roots compared as sets in every fresh check: {cover:?}"
    );
    println!(
        "{} fresh checks made, {} put off for the focus",
        summary.fresh, cover.fresh_skipped
    );
    assert_fresh_floor(summary.fresh, cover.fresh_skipped);
}

/// `run` passes with `plant` applied to the live window's phases, every
/// op kind came up, and so did the cases the ops are there for.
fn passes_and_covers(run: Run, plant: impl FnOnce(&mut Phases)) {
    let summary =
        incremental::check_with(&run, plant).unwrap_or_else(|failure| panic!("{failure}"));
    println!("{summary:?}");
    assert_eq!(summary.ops, run.ops);
    assert!(summary.clock_moved, "the root's Builds read one clock only");
    for kind in [
        "mount",
        "unmount",
        "move",
        "flags",
        "reserve",
        "rows",
        "store",
        "set",
        "push",
        "peer",
        "swap",
        "reads",
        "phase write",
        "spin",
        "viewport",
        "sidebar",
        "data",
        "box",
        "rebind",
        "reorder",
        "fire",
        "memo input",
        "palette",
        "full",
    ] {
        assert!(
            summary.by_kind.get(kind).is_some_and(|n| *n > 0),
            "no {kind}: {summary:?}"
        );
    }
    // The cases the ops are there for came up.
    assert!(summary.deferred > 0, "no deferred run: {summary:?}");
    assert!(
        summary.spilled > 0,
        "no events left by the budget: {summary:?}"
    );
    assert!(summary.spun > 0, "no deferred Build: {summary:?}");
    for shared in 0..2 {
        assert!(
            summary.shared_equal[shared] > 0 && summary.shared_unequal[shared] > 0,
            "no equal or no unequal store into Shared {shared}: {summary:?}"
        );
    }
    assert!(
        summary.returns > 0,
        "no row child back under the constraints of the frame before last: {summary:?}"
    );
    assert!(
        summary.rebinds[0] > 0 && summary.rebinds_read > 0,
        "no equal rebind, or no unequal one a lane read: {summary:?}"
    );
    assert!(
        summary.late_runs > 0 && summary.dry_runs > summary.late_runs,
        "no dry query, or none run late (rule 4): {summary:?}"
    );
    assert!(
        summary.rounds[1] > 0,
        "no frame with a third layout round (a nested pair): {summary:?}"
    );
    // A stale frame's layout check holds the runner's model, which mirrors
    // kui-core, not a fresh layout: such frames stay a few in a hundred
    // (the long run had 576 in 22,247 steps).
    assert!(
        summary.stale > 0 && summary.stale * 20 <= summary.steps,
        "{} stale frames in {} steps: {summary:?}",
        summary.stale,
        summary.steps
    );
    assert!(
        summary.memo_inputs[0] > 0 && summary.memo_inputs[1] > 0,
        "no memo input whose memos stayed equal, or none that changed one: {summary:?}"
    );
    // Text leaves: a new width repainted one at an unchanged size; a
    // wrapping label wrapped beside a sidebar at A5's widths, and at 189
    // at scale 1.5; a cut label was cut where its rect shows it.
    assert!(
        summary.text_repaints > 0,
        "no text Paint at an unchanged size: {summary:?}"
    );
    assert!(
        summary.wrapped_beside[0] > 0 && summary.wrapped_beside[1] > 0,
        "no label wrapped beside a 180 or 189 sidebar, or none at 189 at 1.5: {summary:?}"
    );
    assert!(
        summary.cut_seen > 0,
        "no cut label cut in view: {summary:?}"
    );
    // Paint drew, re-recorded and emptied segments.
    assert!(summary.peak_segments >= 16, "few segments: {summary:?}");
    assert!(
        summary.segment_writes > summary.peak_segments as u64,
        "no re-record: {summary:?}"
    );
    assert!(summary.segment_removals > 0, "no removal: {summary:?}");
    // Deferred runs put fresh comparisons off; a loop that deferred for
    // ever would starve them. At least half of those owed are made.
    let owed = summary.steps / run.fresh_every;
    assert!(
        summary.fresh * 2 >= owed,
        "{} of {owed} fresh comparisons: {summary:?}",
        summary.fresh
    );
    // The probes went through hit indexes, and found targets.
    assert!(
        summary.indexed * 2 > summary.steps,
        "a hit index in {} of {} steps: {summary:?}",
        summary.indexed,
        summary.steps
    );
    assert!(
        summary.probe_hits > 0,
        "no probe found a target: {summary:?}"
    );
    assert!(
        summary.wrap_steps > 0 && summary.shrink_steps > 0 && summary.positioned_steps > 0,
        "F-430 oracle coverage missing (wrap={}, shrink={}, positioned={}): {summary:?}",
        summary.wrap_steps,
        summary.shrink_steps,
        summary.positioned_steps,
    );
}

/// A run with `mutant` planted on the live table: it must fail.
fn hunt(mutant: Mutant) -> Failure {
    hunt_past(mutant, &[])
}

/// [`hunt`] with `ignore` not checked.
fn hunt_past(mutant: Mutant, ignore: &'static [Check]) -> Failure {
    let run = Run {
        ignore,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| phases.plant_table(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    failure
}

/// A run with `mutant` planted on the live edges, `ignore` not checked:
/// it must fail.
fn hunt_edges(mutant: EdgeMutant, ignore: &'static [Check]) -> Failure {
    let run = Run {
        ignore,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| phases.plant_edges(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    failure
}

/// The child left may be a virtual list's item, which only the checks
/// that count nodes see.
#[test]
fn an_unmount_that_leaves_a_child_mounted_is_caught() {
    let failure = hunt(Mutant::UnmountLeavesChild);
    for check in [Check::UnmountReport, Check::Reachable, Check::Totals] {
        assert!(failure.failed(check), "{check:?}: {failure}");
    }
}

/// Past the items left: a model node left is in the projection, and a
/// fresh window lacks it.
#[test]
fn an_unmount_that_leaves_a_model_node_mounted_is_caught() {
    const COUNTS: &[Check] = &[Check::UnmountReport, Check::Reachable, Check::Totals];
    let failure = hunt_past(Mutant::UnmountLeavesChild, COUNTS);
    for check in [Check::Structure, Check::Fresh] {
        assert!(failure.failed(check), "{check:?}: {failure}");
    }
}

#[test]
fn a_slot_that_keeps_its_generation_is_caught() {
    let failure = hunt(Mutant::GenerationStays);
    assert!(failure.failed(Check::StaleIds), "{failure}");
}

#[test]
fn a_row_block_that_keeps_its_generation_is_caught() {
    let failure = hunt(Mutant::RowGenerationStays);
    assert!(failure.failed(Check::StaleRows), "{failure}");
}

/// A kept-label move beside nodes labelled in the same frame can invert
/// the labels around them, and labelling them then fails a subtraction (a
/// debug overflow panic) before any check runs; from the suite's seed the
/// first such move does. From this seed the order check sees the first.
#[test]
fn a_move_that_keeps_its_draw_order_labels_is_caught() {
    let run = Run {
        seed: 0x4b55_495f_4855_4e54,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| {
        phases.plant_table(Mutant::MoveKeepsLabels);
    })
    .expect_err("the planted bug went unseen");
    println!("MoveKeepsLabels: {failure}");
    assert!(failure.failed(Check::Order), "{failure}");
}

#[test]
fn a_dropped_reverse_edge_is_caught() {
    let failure = hunt_edges(EdgeMutant::DropEdge, &[]);
    assert!(failure.failed(Check::Edges), "{failure}");
}

/// Without the edge check, the reader a dropped edge no longer reaches
/// is missed by the next change.
#[test]
fn a_dropped_reverse_edge_is_caught_by_the_lanes_that_run() {
    let failure = hunt_edges(EdgeMutant::DropEdge, &[Check::Edges]);
    assert!(failure.failed(Check::Lanes), "{failure}");
}

#[test]
fn a_stale_back_pointer_is_caught() {
    let failure = hunt_edges(EdgeMutant::StaleBack, &[]);
    assert!(failure.failed(Check::Edges), "{failure}");
}

/// Without the edge check, a stale back pointer leaves the edges changed
/// by a batch that changed no read list. The lanes that run may show it
/// first (the next test), so they are off too.
#[test]
fn a_stale_back_pointer_is_caught_without_the_edge_check() {
    let failure = hunt_edges(EdgeMutant::StaleBack, &[Check::Edges, Check::Lanes]);
    assert!(failure.failed(Check::EdgeWrites), "{failure}");
}

/// Without either edge check, a stale back pointer leaves a reverse entry
/// behind when its reader stops reading the source, so the source's next
/// change re-runs a node that no longer reads it.
#[test]
fn a_stale_back_pointer_is_caught_by_the_lanes_that_run() {
    let failure = hunt_edges(EdgeMutant::StaleBack, &[Check::Edges, Check::EdgeWrites]);
    assert!(failure.failed(Check::Lanes), "{failure}");
}

/// The control: leaves that read their list rotated every other run
/// rewrite edges in batches that changed no read list.
#[test]
fn an_alternating_read_order_is_caught() {
    let run = Run {
        ignore: &[Check::Edges, Check::Fresh],
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, incremental::plant_alternating)
        .expect_err("the alternating reads went unseen");
    println!("alternating: {failure}");
    assert!(failure.failed(Check::EdgeWrites), "{failure}");
}

/// A run with `mutant` planted on the live layout, every check but
/// `check` and the ones it needs ignored: it must fail `check`.
fn hunt_layout(mutant: LayoutMutant, check: Check) {
    hunt_layout_over(mutant, check, Run::HUNT.ops);
}

/// [`hunt_layout`] over `ops` ops: for a bug that shows only once the
/// generator has built a two-pass parent over a deep enough subtree.
fn hunt_layout_over(mutant: LayoutMutant, check: Check, ops: usize) {
    // A wrong rect moves the model's hit targets too.
    const LAYOUT: &[Check] = &[
        Check::Frames,
        Check::Lanes,
        Check::Edges,
        Check::EdgeWrites,
        Check::Fresh,
        Check::Hits,
    ];
    const LANES: &[Check] = &[
        Check::Frames,
        Check::Layout,
        Check::Edges,
        Check::EdgeWrites,
        Check::Fresh,
        Check::Hits,
    ];
    const EDGES: &[Check] = &[
        Check::Frames,
        Check::Lanes,
        Check::Layout,
        Check::EdgeWrites,
        Check::Fresh,
        Check::Hits,
    ];
    let ignore = match check {
        Check::Layout => LAYOUT,
        Check::Lanes => LANES,
        Check::Edges => EDGES,
        _ => unreachable!("a layout bug is hunted by Layout, Lanes or Edges"),
    };
    let run = Run {
        ignore,
        ops,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| phases.plant_layout(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    assert!(failure.failed(check), "{check:?}: {failure}");
}

/// F-9: the commit before last answers, its subtree laid out since under
/// other constraints.
#[test]
fn a_commit_that_hits_the_commit_before_last_is_caught() {
    hunt_layout(LayoutMutant::CommitHitsPrevious, Check::Layout);
}

#[test]
fn a_hit_under_new_constraints_is_caught() {
    hunt_layout(LayoutMutant::HitIgnoresConstraints, Check::Layout);
}

#[test]
fn a_size_change_that_does_not_climb_is_caught() {
    hunt_layout(LayoutMutant::NoClimb, Check::Layout);
}

#[test]
fn a_size_change_that_does_not_climb_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::NoClimb, Check::Lanes);
}

#[test]
fn a_mount_that_does_not_mark_its_parent_is_caught() {
    hunt_layout(LayoutMutant::NoParentMark, Check::Layout);
}

#[test]
fn a_mount_that_does_not_mark_its_parent_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::NoParentMark, Check::Lanes);
}

/// A child's new flex factor leaves its row laid out by the old one.
#[test]
fn new_parent_data_that_does_not_mark_the_parent_is_caught() {
    hunt_layout(LayoutMutant::NoDataMark, Check::Layout);
}

#[test]
fn new_parent_data_that_does_not_mark_the_parent_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::NoDataMark, Check::Lanes);
}

/// Sizes stay right: only the runs past the cutoff show.
#[test]
fn a_climb_past_an_unchanged_size_is_caught() {
    hunt_layout(LayoutMutant::CutoffNeverStops, Check::Lanes);
}

/// Sizes stay right: only the runs a hit would have saved show.
#[test]
fn a_commit_that_never_hits_is_caught() {
    hunt_layout(LayoutMutant::NeverHits, Check::Lanes);
}

/// The long hunt's ops: with the text leaves and the painting leaves, the
/// slowest planted dry bug (`NoDryWalk`, seen by the layout) shows at step
/// 2,711 (about 12,440 ops), and `CommitHitsSpare` at step 1,784 (about
/// 8,150). Their place moves with the generator's rules and the text
/// leaves' words: `NoDryWalk` showed at 5,700 ops before the text leaves
/// and at 8,600 to 18,300 as their words changed, so the cap keeps a wide
/// margin.
const LONG_HUNT: usize = 40_000;

/// Design §8's example: a dry query under c1, a commit under c2, then a
/// commit under c1 answered by the spare, its subtree still laid out under
/// c2.
#[test]
fn a_commit_that_hits_the_spare_is_caught() {
    hunt_layout_over(LayoutMutant::CommitHitsSpare, Check::Layout, LONG_HUNT);
}

/// The spare's answer skips the dry run the model makes.
#[test]
fn a_commit_that_hits_the_spare_is_caught_by_the_lanes_that_run() {
    hunt_layout_over(LayoutMutant::CommitHitsSpare, Check::Lanes, LONG_HUNT);
}

/// Rule 1: a two-pass parent's log lacks what its questions read. Only
/// the edge check sees it: each asked child is also committed, so its own
/// reads mark it and the rule 2 walk marks the parent.
#[test]
fn a_dry_read_not_charged_is_caught() {
    hunt_layout(LayoutMutant::DryReadNotCharged, Check::Edges);
}

/// Rule 4: a child asked about at its committed constraints, then
/// committed under others, is never run for real under the first. The
/// edges see it only when the late run would have read otherwise.
#[test]
fn a_dry_hit_never_run_late_is_caught() {
    hunt_layout_over(LayoutMutant::DryHitNeverLate, Check::Edges, LONG_HUNT);
}

#[test]
fn a_dry_hit_never_run_late_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::DryHitNeverLate, Check::Lanes);
}

/// Rule 2: a mount inside an asked subtree leaves the asker as it was.
#[test]
fn a_mark_that_does_not_walk_past_a_dry_run_is_caught() {
    hunt_layout(LayoutMutant::NoDryWalk, Check::Lanes);
}

#[test]
fn a_mark_that_does_not_walk_past_a_dry_run_is_caught_by_the_layout() {
    hunt_layout_over(LayoutMutant::NoDryWalk, Check::Layout, LONG_HUNT);
}

/// Rule 3: a later run's question answered without its reads.
#[test]
fn a_spare_that_outlives_its_run_is_caught() {
    hunt_layout(LayoutMutant::SpareOutlivesRun, Check::Edges);
}

#[test]
fn a_spare_that_outlives_its_run_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::SpareOutlivesRun, Check::Lanes);
}

/// F-132: a virtual list keeps the rows of its old constraints.
#[test]
fn new_constraints_that_list_no_second_round_are_caught() {
    hunt_layout(LayoutMutant::NoSecondRound, Check::Layout);
}

#[test]
fn new_constraints_that_list_no_second_round_are_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::NoSecondRound, Check::Lanes);
}

/// F-211c: a text leaf measured at a new width keeps its size, and its
/// Paint does not run, though its lines may break otherwise.
#[test]
fn text_at_a_new_width_left_unpainted_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::NoTextRepaint, Check::Lanes);
}

/// The same, seen by the width its last Paint drew at.
#[test]
fn text_at_a_new_width_left_unpainted_is_caught_by_the_layout() {
    hunt_layout(LayoutMutant::NoTextRepaint, Check::Layout);
}

/// F-211c: Measure's text shaped with no width: the wrapping and cut
/// leaves take their unbounded size.
#[test]
fn text_shaped_with_no_width_is_caught() {
    hunt_layout(LayoutMutant::TextIgnoresWidth, Check::Layout);
}

/// F-427: Measure runner skipping node-level `BoxProps` leaves boxed nodes at
/// their outer constraints.
#[test]
fn box_props_ignored_by_runner_is_caught() {
    hunt_layout(LayoutMutant::BoxIgnored, Check::Layout);
}

/// F-427: Changing a node's `BoxProps` without marking its Measure leaves
/// stale sizes and skips the expected Measure run.
#[test]
fn box_props_change_that_marks_nothing_is_caught() {
    hunt_layout(LayoutMutant::BoxNoMark, Check::Layout);
}

#[test]
fn box_props_change_that_marks_nothing_is_caught_by_the_lanes_that_run() {
    hunt_layout(LayoutMutant::BoxNoMark, Check::Lanes);
}

/// F-427: A cache hit on a boxed node that wrongly re-clamps instead of
/// returning the committed size is caught by the layout check.
#[test]
fn box_props_wrong_clamp_on_hit_is_caught() {
    hunt_layout(LayoutMutant::BoxOnHit, Check::Layout);
}

/// F-427: Comparing outer instead of inner constraints misses second-round
/// Builds and text repaints when a box changes under unchanged outer bounds.
#[test]
fn box_props_outer_compare_is_caught() {
    let run = Run {
        ignore: &[
            Check::Frames,
            Check::Lanes,
            Check::Edges,
            Check::EdgeWrites,
            Check::Fresh,
            Check::Hits,
            Check::Totals,
        ],
        ops: LONG_HUNT,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| {
        phases.plant_layout(LayoutMutant::BoxKeepsOuterCompare);
    })
    .expect_err("the planted bug went unseen");
    println!("BoxKeepsOuterCompare: {failure}");
    assert!(failure.failed(Check::Layout), "Layout: {failure}");
}

#[test]
fn box_props_outer_compare_is_caught_by_the_lanes_that_run() {
    hunt_layout_over(LayoutMutant::BoxKeepsOuterCompare, Check::Lanes, LONG_HUNT);
}

/// A run with `mutant` planted on the live `Shared` writers, `ignore` not
/// checked: it must fail `check`.
fn hunt_stores(mutant: StoreMutant, ignore: &'static [Check], check: Check) {
    let run = Run {
        ignore,
        ..Run::HUNT
    };
    let failure = incremental::check_with_shared(&run, |tx| tx.plant(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    assert!(failure.failed(check), "{check:?}: {failure}");
}

/// "Equality ignored": an equal store marks, so its readers re-run.
#[test]
fn an_equal_shared_store_that_marks_is_caught_by_the_lanes_that_run() {
    hunt_stores(StoreMutant::EqualityIgnored, &[Check::Frames], Check::Lanes);
}

/// "Equality on the wrong side": an unequal store is skipped, so its
/// readers keep the old value.
#[test]
fn a_shared_compare_on_the_wrong_side_is_caught_by_the_outputs() {
    hunt_stores(
        StoreMutant::EqualityInverted,
        &[Check::Frames, Check::Lanes, Check::Fresh],
        Check::Outputs,
    );
}

/// A run with `mutant` planted on the live hit index: the probes must
/// fail.
fn hunt_hits(mutant: HitMutant) {
    let failure = incremental::check_with(&Run::HUNT, |phases| phases.plant_hits(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    assert!(failure.failed(Check::Hits), "{failure}");
}

#[test]
fn a_missing_refit_is_caught_by_the_probes() {
    hunt_hits(HitMutant::NoRefit);
}

#[test]
fn a_missing_rebuild_is_caught_by_the_probes() {
    hunt_hits(HitMutant::NoRebuild);
}

#[test]
fn a_refit_of_a_stale_leaf_is_caught_by_the_probes() {
    hunt_hits(HitMutant::StaleLeaf);
}

/// A shift that leaves the slots as they were: the frame's refits skip
/// the moved leaves. (`NoShift` leaves the leaves out of the children's
/// order, and the next extension panics on that before a probe looks;
/// kui-core's stack test catches it.)
#[test]
fn a_shift_that_keeps_the_slots_is_caught_by_the_probes() {
    hunt_hits(HitMutant::ShiftKeepsSlots);
}

/// A run with `mutant` planted on the live reconcile, `ignore` not
/// checked: it must fail `check`.
fn hunt_reconcile(mutant: ReconcileMutant, ignore: &'static [Check], check: Check) {
    let run = Run {
        ignore,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| phases.plant_reconcile(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    assert!(failure.failed(check), "{check:?}: {failure}");
}

/// "Equality ignored": an equal rebind re-runs the child's props lanes.
#[test]
fn an_equal_rebind_that_reruns_is_caught_by_the_lanes_that_run() {
    hunt_reconcile(ReconcileMutant::EqualityIgnored, &[], Check::Lanes);
}

/// "Equality inverted": an unequal rebind is skipped, so the lanes that
/// read the props keep the old ones.
#[test]
fn an_inverted_rebind_compare_is_caught_by_the_outputs() {
    hunt_reconcile(
        ReconcileMutant::EqualityInverted,
        // The props size the leaves, so a wrong rect moves the hit targets.
        &[
            Check::Lanes,
            Check::Frames,
            Check::Fresh,
            Check::Layout,
            Check::Hits,
        ],
        Check::Outputs,
    );
}

/// "Mask drops a lane": an unequal rebind leaves Paint out, though Paint
/// read the props.
#[test]
fn a_rebind_that_drops_a_masked_lane_is_caught_by_the_lanes_that_run() {
    hunt_reconcile(ReconcileMutant::MaskDrops(PAINT), &[], Check::Lanes);
}

/// The same bug with the lanes unchecked: the Paint that did not re-run
/// saw the old props.
#[test]
fn a_rebind_that_drops_a_masked_lane_is_caught_by_the_outputs() {
    hunt_reconcile(
        ReconcileMutant::MaskDrops(PAINT),
        &[Check::Lanes, Check::Frames, Check::Fresh],
        Check::Outputs,
    );
}

/// A run with `mutant` planted on the live memos and their recheck off,
/// `ignore` not checked: it must fail `check`.
fn hunt_memos(mutant: MemoMutant, ignore: &'static [Check], check: Check) {
    let run = Run {
        ignore,
        ..Run::HUNT
    };
    let failure = incremental::check_with(&run, |phases| {
        phases.set_recheck_memos(false);
        phases.plant_memos(mutant);
    })
    .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    assert!(failure.failed(check), "{check:?}: {failure}");
}

/// What a memo's wrong value also moves: the runs, the frames, the sizes
/// and the hit targets.
const MEMO_OUTPUTS: &[Check] = &[
    Check::Lanes,
    Check::Frames,
    Check::Fresh,
    Check::Layout,
    Check::Hits,
];

/// "Backdate always": a recompute that changed is kept as equal, so the
/// memo's readers are skipped and keep the old value.
#[test]
fn a_memo_that_always_backdates_is_caught_by_the_outputs() {
    hunt_memos(MemoMutant::BackdateAlways, MEMO_OUTPUTS, Check::Outputs);
}

/// The same bug with the recheck on, as the oracle's windows run: the
/// first result kept as equal that is not stops the window.
#[test]
#[should_panic(expected = "Config::recheck_memos")]
fn a_memo_that_always_backdates_is_caught_by_the_recheck() {
    let result = incremental::check_with(&Run::HUNT, |phases| {
        phases.plant_memos(MemoMutant::BackdateAlways);
    });
    println!("not stopped: {result:?}");
}

/// "Skip a lane that did read": the upgrade walk passes the node readers
/// by, so a second check-dirty reader of a memo that changed is skipped.
#[test]
fn a_skipped_memo_reader_is_caught_by_the_lanes_that_run() {
    hunt_memos(MemoMutant::SkipCheck, &[], Check::Lanes);
}

/// The same bug with the lanes unchecked: the skipped reader saw the
/// memo's old value.
#[test]
fn a_skipped_memo_reader_is_caught_by_the_outputs() {
    hunt_memos(MemoMutant::SkipCheck, MEMO_OUTPUTS, Check::Outputs);
}

/// A run with `mutant` planted on the live painter: it must fail every
/// one of `checks`, at the first step it shows in.
fn hunt_paint(mutant: PaintMutant, checks: &[Check]) {
    let failure = incremental::check_with(&Run::HUNT, |phases| phases.plant_paint(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    for &check in checks {
        assert!(failure.failed(check), "{check:?}: {failure}");
    }
}

#[test]
fn an_equal_re_record_that_is_written_is_caught() {
    hunt_paint(PaintMutant::CutoffNeverFires, &[Check::Writes]);
}

#[test]
fn an_unmount_that_keeps_its_segment_is_caught() {
    hunt_paint(
        PaintMutant::UnmountKeepsSegment,
        &[Check::Records, Check::Store],
    );
}

#[test]
fn a_segment_that_stops_drawing_and_is_kept_is_caught() {
    hunt_paint(
        PaintMutant::EmptyKeepsSegment,
        &[Check::Records, Check::Store],
    );
}

#[test]
fn a_relabel_that_sends_no_key_edit_is_caught() {
    hunt_paint(PaintMutant::RelabelDropsEdit, &[Check::Store]);
}

#[test]
fn a_move_that_skips_the_origin_row_is_caught() {
    hunt_paint(PaintMutant::MoveSkipsOriginRow, &[Check::Records]);
}

#[test]
fn a_full_replay_without_the_palette_is_caught() {
    hunt_paint(PaintMutant::FullSkipsPalette, &[Check::Replay]);
}

#[test]
fn dropped_glyph_slot_assignments_are_caught() {
    hunt_paint(PaintMutant::DropSlotAssign, &[Check::Records]);
}

#[test]
fn dropped_given_bounds_are_caught() {
    hunt_paint(
        PaintMutant::DropGivenBounds,
        &[Check::Records, Check::Store],
    );
}

/// Kept runs gone wrong inside a FULL frame (it spoils the kept runs it is
/// about to push, so the chunk is written empty) are caught by the replay
/// check: the replay writes every chunk from its records (F-682). While it
/// pushed the kept runs, it pushed the spoiled ones too and agreed with the
/// drawing side the FULL built; only the records and store checks saw them.
#[test]
fn kept_runs_spoiled_in_a_full_frame_are_caught_by_the_replay() {
    hunt_paint(PaintMutant::KeptRunsSpoil, &[Check::Replay]);
}

/// Every check but the recheck off: a dropped Paint edge leaves a painting
/// node that should have re-painted with its old records, and re-running
/// its Paint shows it. (The edge is a Paint one so layout stays right: a
/// dropped Measure edge, unchecked, trips layout's own debug checks.)
#[test]
fn a_paint_that_should_have_re_run_is_caught_by_the_recheck() {
    const ALL_BUT_RECHECK: &[Check] = &[
        Check::Refused,
        Check::Frames,
        Check::Structure,
        Check::UnmountReport,
        Check::StaleIds,
        Check::StaleRows,
        Check::Reachable,
        Check::RowsDisjoint,
        Check::Totals,
        Check::Order,
        Check::Demand,
        Check::Lanes,
        Check::Layout,
        Check::Edges,
        Check::EdgeWrites,
        Check::Outputs,
        Check::Fresh,
        Check::Hits,
        Check::Premise,
        Check::Records,
        Check::Store,
        Check::Writes,
        Check::Replay,
    ];
    let failure = hunt_edges(EdgeMutant::DropPaintEdge, ALL_BUT_RECHECK);
    assert!(failure.failed(Check::Recheck), "{failure}");
}

/// A pop-ups' hunt with `mutant` planted on the live pop-up layer: it
/// must fail, `check` among the failures.
fn hunt_popup(mutant: PopupMutant, check: Check) {
    let failure = incremental::check_with(&Run::PORTAL_HUNT, |phases| phases.plant_popup(mutant))
        .expect_err("the planted bug went unseen");
    println!("{mutant:?}: {failure}");
    assert!(failure.failed(check), "{check:?}: {failure}");
}

#[test]
fn a_pop_up_that_builds_before_its_owner_is_caught() {
    hunt_popup(PopupMutant::PortalBuildsFirst, Check::Structure);
}

#[test]
fn an_owner_that_never_closes_what_it_stopped_naming_is_caught() {
    hunt_popup(PopupMutant::PortalNotSwept, Check::Popups);
}

#[test]
fn a_pop_up_that_ignores_its_tier_is_caught() {
    hunt_popup(PopupMutant::TierIgnored, Check::Structure);
}

#[test]
fn a_closing_pop_up_that_takes_hits_is_caught() {
    hunt_popup(PopupMutant::ClosingTakesHits, Check::Hits);
}

#[test]
fn an_owned_state_that_outlives_its_pane_is_caught() {
    hunt_popup(PopupMutant::OwnedStateLeaks, Check::States);
}

#[test]
fn a_placement_that_measures_again_is_caught() {
    hunt_popup(PopupMutant::PlaceRemeasures, Check::Lanes);
}

#[test]
fn a_dismissal_fired_inside_its_frame_is_caught() {
    hunt_popup(PopupMutant::DismissFiredInFrame, Check::Popups);
}
