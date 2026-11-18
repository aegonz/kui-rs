//! Audit I2: paint-only marking and clearing must be O(changed), not
//! O(tree).
//!
//! The rebuild axis marks dirty ids through the `DirtyPathIndex`
//! (O(dirty × depth)); before I2 the paint axis always walked the full
//! tree to mark (`mark_paint_only_in_tree`) and walked it AGAIN every
//! rendered frame to clear (`clear_paint_in_tree`). On an idle
//! dashboard (ADR-032's target: a pulse dot + clock ticking through
//! `DirtyKind::Paint` observables) every animation frame paid 2× O(n)
//! tree walks for O(1) real work.
//!
//! These tests pin the post-I2 contract with visit counters:
//! - one paint mark in a wide tree visits O(depth) nodes, not O(n);
//! - the scoped post-frame clear visits only marked subtrees
//!   (O(fanout × depth)), not the whole tree;
//! - the G5 fallback semantics carry over: absent paint ids do not
//!   rebuild the path index; stale paths with live ids re-collect it
//!   exactly once.

use super::support::*;
use crate::component::VStack;
use rustc_hash::FxHashSet;

/// Fanout per level. Tree: root VStack → FAN VStacks → FAN×FAN leaves,
/// so ~ 1 + FAN + FAN² nodes (plus per-child wrappers, which only adds
/// to the margin these assertions enjoy).
const FAN: usize = 32;

/// Total element count lower bound (root + mid + leaves).
const TREE_NODES: u64 = (1 + FAN + FAN * FAN) as u64;

struct FanTree {
    reconciler: Reconciler,
    /// Leaf ids by (mid-child index, leaf index).
    leaf_ids: Vec<Vec<ElementId>>,
}

/// Build root → FAN mid containers → FAN leaves each, reconcile twice
/// (clears initial rebuild flags, warms the dirty-path index), then
/// wipe the build-time paint flags with the full clear so every test
/// starts from a paint-clean tree.
fn warmed_fan_tree(env: &Environment) -> FanTree {
    warmed_fan_tree_with_flagless_leaf(env, None)
}

/// [`warmed_fan_tree`] whose leaf at `flagless` keeps no dirty flags.
fn warmed_fan_tree_with_flagless_leaf(
    env: &Environment,
    flagless: Option<(usize, usize)>,
) -> FanTree {
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let leaf_ids: Vec<Vec<ElementId>> = (0..FAN)
        .map(|_| (0..FAN).map(|_| ElementId::new()).collect())
        .collect();

    let mids: Vec<Box<dyn AnyView>> = leaf_ids
        .iter()
        .enumerate()
        .map(|(mid, ids)| {
            let leaves: Vec<Box<dyn AnyView>> = ids
                .iter()
                .enumerate()
                .map(|(leaf, id)| {
                    if flagless == Some((mid, leaf)) {
                        Box::new(FlaglessView {
                            id: *id,
                            rebuilds: Arc::default(),
                        }) as Box<dyn AnyView>
                    } else {
                        Box::new(ReactiveView {
                            value: 1,
                            id: Some(*id),
                        }) as Box<dyn AnyView>
                    }
                })
                .collect();
            Box::new(VStack::new(leaves)) as Box<dyn AnyView>
        })
        .collect();
    let view = VStack::new(mids);

    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
    // Initial builds leave needs_paint set tree-wide (no paint pass has
    // run in these reconciler-level tests); the full clear wipes them.
    reconciler.clear_paint_flags();
    FanTree {
        reconciler,
        leaf_ids,
    }
}

fn set_of(id: ElementId) -> FxHashSet<ElementId> {
    let mut set = FxHashSet::default();
    set.insert(id);
    set
}

/// Assert no node in the subtree carries `needs_paint` or
/// `descendant_needs_paint`.
fn assert_paint_clean(element: &dyn AnyElement, label: &str) {
    let flags = element.dirty_flags();
    assert!(
        !flags.needs_paint() && !flags.descendant_needs_paint(),
        "{label}: element {:?} still paint-dirty after clear \
         (needs_paint={}, descendant_needs_paint={})",
        element.element_id(),
        flags.needs_paint(),
        flags.descendant_needs_paint(),
    );
    for child in element.children() {
        assert_paint_clean(child.as_ref(), label);
    }
}

#[test]
fn paint_only_mark_visits_path_not_tree() {
    let env = Environment::new();
    let FanTree {
        mut reconciler,
        leaf_ids,
    } = warmed_fan_tree(&env);

    let target = leaf_ids[FAN / 2][FAN / 2];
    let before = reconciler.paint_mark_visits();
    reconciler.apply_paint_only(&set_of(target));
    let visits = reconciler.paint_mark_visits() - before;

    // Path = root → mid → leaf wrappers; budget leaves generous room
    // for per-level wrapper nodes while staying orders of magnitude
    // below the tree size.
    assert!(
        visits <= 16,
        "one paint mark must navigate the cached path (O(depth)), not \
         walk the tree: visited {visits} nodes of ~{TREE_NODES}"
    );

    // The mark itself must have landed: leaf needs_paint, ancestors
    // aggregate, and nothing on the rebuild axis.
    let root = reconciler.root().unwrap();
    let root_flags = root.dirty_flags();
    assert!(
        root_flags.descendant_needs_paint(),
        "root must aggregate the descendant paint mark"
    );
    assert!(
        !root_flags.rebuild_needed() && !root_flags.descendant_dirty(),
        "paint-only mark must not touch the rebuild axis"
    );
}

// An element that keeps no dirty flags is painted whenever its parent paints,
// so a paint mark on it has no flag to set. What the mark owes is the paint
// aggregate on the path above the element: a repaint boundary there reads it
// before it replays a capture. The mark is served by the cached path like any
// other, and the scoped clear resets what it set.
#[test]
fn a_paint_mark_on_an_element_without_dirty_flags_aggregates_along_its_path() {
    for stale_path in [false, true] {
        let env = Environment::new();
        let at = (FAN / 2, FAN / 2);
        let FanTree {
            mut reconciler,
            leaf_ids,
        } = warmed_fan_tree_with_flagless_leaf(&env, Some(at));
        let target = leaf_ids[at.0][at.1];

        reconciler.apply_paint_only(&set_of(leaf_ids[0][0]));
        reconciler.clear_paint_flags_scoped();
        if stale_path {
            reconciler
                .root_mut()
                .unwrap()
                .children_mut()
                .swap(at.0, FAN - 1);
        }

        let index_rebuilds = reconciler.dirty_path_rebuild_invocations();
        let before = reconciler.paint_mark_visits();
        reconciler.apply_paint_only(&set_of(target));
        let visits = reconciler.paint_mark_visits() - before;

        let root = reconciler.root().unwrap();
        assert!(
            root.dirty_flags().descendant_needs_paint(),
            "stale path: {stale_path}"
        );
        let mid = if stale_path { FAN - 1 } else { at.0 };
        assert!(root.children()[mid].dirty_flags().descendant_needs_paint());
        if stale_path {
            assert_eq!(
                reconciler.dirty_path_rebuild_invocations() - index_rebuilds,
                1,
                "a live id behind a stale path re-collects the index once"
            );
        } else {
            assert!(visits <= 16, "visited {visits} nodes of ~{TREE_NODES}");
            assert_eq!(reconciler.dirty_path_rebuild_invocations(), index_rebuilds);
        }

        reconciler.clear_paint_flags_scoped();
        assert_paint_clean(reconciler.root().unwrap(), "after the scoped clear");
    }
}

#[test]
fn scoped_clear_visits_only_marked_subtrees() {
    let env = Environment::new();
    let FanTree {
        mut reconciler,
        leaf_ids,
    } = warmed_fan_tree(&env);

    reconciler.apply_paint_only(&set_of(leaf_ids[0][0]));

    let before = reconciler.paint_clear_visits();
    reconciler.clear_paint_flags_scoped();
    let visits = reconciler.paint_clear_visits() - before;

    // The aggregate-gated descent inspects the children of each node on
    // a marked path: root's FAN children + the marked mid's FAN children
    // + wrappers. Far below the ~TREE_NODES full walk.
    let budget = (4 * FAN + 16) as u64;
    assert!(
        visits <= budget,
        "scoped clear must follow descendant_needs_paint aggregates \
         (budget {budget}), not walk the tree: visited {visits} nodes \
         of ~{TREE_NODES}"
    );

    assert_paint_clean(reconciler.root().unwrap(), "scoped clear, one leaf");
}

#[test]
fn scoped_clear_handles_multiple_marked_subtrees() {
    let env = Environment::new();
    let FanTree {
        mut reconciler,
        leaf_ids,
    } = warmed_fan_tree(&env);

    // Three leaves across distinct mid subtrees, plus a mid container
    // itself — the clear must service every marked path and reset the
    // aggregates on the way down.
    let mut ids = FxHashSet::default();
    ids.insert(leaf_ids[0][0]);
    ids.insert(leaf_ids[FAN / 2][3]);
    ids.insert(leaf_ids[FAN - 1][FAN - 1]);
    reconciler.apply_paint_only(&ids);

    reconciler.clear_paint_flags_scoped();
    assert_paint_clean(reconciler.root().unwrap(), "scoped clear, multi leaf");

    // A second mark→clear cycle must work identically (the cleared
    // aggregates must not leave the gate blind to fresh marks).
    reconciler.apply_paint_only(&set_of(leaf_ids[1][1]));
    let root_flags = reconciler.root().unwrap().dirty_flags();
    assert!(
        root_flags.descendant_needs_paint(),
        "fresh mark after a scoped clear must re-aggregate"
    );
    reconciler.clear_paint_flags_scoped();
    assert_paint_clean(reconciler.root().unwrap(), "second cycle");
}

#[test]
fn absent_paint_id_does_not_rebuild_path_index() {
    // Paint twin of `absent_dirty_id_does_not_rebuild_path_index`
    // (audit G5): a paint id that names no live element — a dead
    // subscriber writing after unmount — must not invalidate +
    // re-collect the index, because the collect pass could never index
    // it either.
    let env = Environment::new();
    let FanTree {
        mut reconciler,
        leaf_ids,
    } = warmed_fan_tree(&env);

    // Warm with one in-tree paint mark.
    reconciler.apply_paint_only(&set_of(leaf_ids[0][0]));
    reconciler.clear_paint_flags_scoped();

    let rebuilds_before = reconciler.dirty_path_rebuild_invocations();
    reconciler.apply_paint_only(&set_of(ElementId::new()));
    let rebuilds_after = reconciler.dirty_path_rebuild_invocations();
    assert_eq!(
        rebuilds_after - rebuilds_before,
        0,
        "an absent paint id must not rebuild the dirty-path index"
    );
}

#[test]
fn stale_paint_path_with_live_id_recollects_index_once() {
    // Counterpart guard (G5 fallback semantics on the paint axis): a
    // missed paint id that IS in the tree means the index is stale; the
    // full-walk fallback must mark it anyway and re-collect the index
    // exactly once so the next mark hits.
    let env = Environment::new();
    let FanTree {
        mut reconciler,
        leaf_ids,
    } = warmed_fan_tree(&env);

    // Warm, then shift topology underneath the index without a
    // structural_version bump.
    reconciler.apply_paint_only(&set_of(leaf_ids[0][0]));
    reconciler.clear_paint_flags_scoped();
    reconciler
        .root_mut()
        .unwrap()
        .children_mut()
        .swap(0, FAN - 1);

    let rebuilds_before = reconciler.dirty_path_rebuild_invocations();
    let target = leaf_ids[0][1];
    reconciler.apply_paint_only(&set_of(target));
    let rebuilds_after = reconciler.dirty_path_rebuild_invocations();
    assert_eq!(
        rebuilds_after - rebuilds_before,
        1,
        "a missed paint id that IS in the tree means the index is stale \
         and must be re-collected exactly once"
    );
    // The fallback walk must still have marked the moved element.
    assert!(
        reconciler
            .root()
            .unwrap()
            .dirty_flags()
            .descendant_needs_paint(),
        "stale-path fallback must still aggregate the mark"
    );

    // The re-collected index serves the next mark without another
    // rebuild and within the O(depth) visit budget.
    reconciler.clear_paint_flags_scoped();
    let visits_before = reconciler.paint_mark_visits();
    reconciler.apply_paint_only(&set_of(target));
    assert_eq!(
        reconciler.dirty_path_rebuild_invocations(),
        rebuilds_after,
        "the re-collected index must serve the next paint mark"
    );
    assert!(
        reconciler.paint_mark_visits() - visits_before <= 16,
        "post-recollect paint mark must hit the index path"
    );
}

#[test]
fn full_clear_still_reaches_unaggregated_flags() {
    // The full walk stays load-bearing for frames whose paint flags are
    // NOT aggregate-covered (a handler's own `mark_paint`, fresh builds,
    // rebuild-implied paint). Pin that it still clears a flag planted
    // with no ancestor aggregate — the exact shape such a mark produces.
    let env = Environment::new();
    let FanTree { mut reconciler, .. } = warmed_fan_tree(&env);

    // Plant a bare needs_paint deep in the tree, bypassing every
    // aggregate (a handler's own `mark_paint`).
    {
        let root = reconciler.root_mut().unwrap();
        let mid = &mut root.children_mut()[2];
        let leaf = &mut mid.children_mut()[2];
        leaf.dirty_flags_mut().unwrap().mark_paint();
    }

    reconciler.clear_paint_flags();
    assert_paint_clean(
        reconciler.root().unwrap(),
        "full clear over unaggregated flags",
    );
}

// The debug check after a scoped clear covers both paint flags. A
// `descendant_needs_paint` aggregate the descent never reached is as stale
// as a leftover `needs_paint`: the next scoped clear would follow it into a
// clean subtree, and a repaint boundary above it would miss its cache.
#[cfg(debug_assertions)]
#[test]
fn the_scoped_clear_check_accepts_a_clean_tree() {
    let env = Environment::new();
    let FanTree {
        mut reconciler,
        leaf_ids,
    } = warmed_fan_tree(&env);
    reconciler.apply_paint_only(&set_of(leaf_ids[3][3]));
    reconciler.clear_paint_flags_scoped();
    reconciler.assert_no_paint_flag_left();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "child path [2, 2] still has descendant_needs_paint")]
fn the_scoped_clear_check_catches_a_leftover_descendant_aggregate() {
    let env = Environment::new();
    let FanTree { mut reconciler, .. } = warmed_fan_tree(&env);

    // Plant a bare aggregate deep in the tree, with nothing above it: the
    // scoped descent never reaches it.
    {
        let root = reconciler.root_mut().unwrap();
        let mid = &mut root.children_mut()[2];
        let leaf = &mut mid.children_mut()[2];
        leaf.dirty_flags_mut()
            .unwrap()
            .set_descendant_needs_paint(true);
    }

    reconciler.clear_paint_flags_scoped();
    reconciler.assert_no_paint_flag_left();
}
