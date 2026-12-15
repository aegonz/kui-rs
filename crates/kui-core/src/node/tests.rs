use kui_records::KindId;

use super::*;

const LEAF: NodeKind = NodeKind::new(1);

fn spec() -> MountSpec {
    MountSpec::new(LEAF)
}

fn kids(t: &NodeTable, id: NodeId) -> Vec<NodeId> {
    t.children(id).unwrap().iter().collect()
}

#[test]
fn children_keep_the_order_they_were_placed_in() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let second = t.mount(Some(root), At::End, spec()).unwrap();
    let fourth = t.mount(Some(root), At::End, spec()).unwrap();
    let first = t.mount(Some(root), At::Start, spec()).unwrap();
    let third = t.mount(Some(root), At::Before(fourth), spec()).unwrap();
    let fifth = t.mount(Some(root), At::After(fourth), spec()).unwrap();
    assert_eq!(kids(&t, root), [first, second, third, fourth, fifth]);
    let back: Vec<_> = t.children(root).unwrap().iter().rev().collect();
    assert_eq!(back, [fifth, fourth, third, second, first]);
    let slots = t.children(root).unwrap();
    assert_eq!(
        (slots.len(), slots.first(), slots.last()),
        (5, Some(first), Some(fifth))
    );
    let node = t.node(third).unwrap();
    assert_eq!(
        (node.prev_sibling(), node.next_sibling()),
        (Some(second), Some(fourth))
    );
    assert_eq!((node.parent(), node.depth()), (Some(root), 1));
    assert_eq!(t.roots().iter().collect::<Vec<_>>(), [root]);
    assert_eq!(t.node(root).unwrap().parent(), None);
}

#[test]
fn a_move_reorders_among_siblings_only() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let other = t.mount(None, At::End, spec()).unwrap();
    let [a, b, c] = [(); 3].map(|()| t.mount(Some(root), At::End, spec()).unwrap());
    let stranger = t.mount(Some(other), At::End, spec()).unwrap();
    t.move_to(a, At::End).unwrap();
    assert_eq!(kids(&t, root), [b, c, a]);
    t.move_to(a, At::Before(b)).unwrap();
    assert_eq!(kids(&t, root), [a, b, c]);
    t.move_to(c, At::After(a)).unwrap();
    assert_eq!(kids(&t, root), [a, c, b]);
    t.move_to(c, At::Start).unwrap();
    assert_eq!(kids(&t, root), [c, a, b]);
    t.move_to(a, At::Before(a)).unwrap();
    t.move_to(a, At::After(a)).unwrap();
    t.move_to(a, At::After(c)).unwrap();
    assert_eq!(
        kids(&t, root),
        [c, a, b],
        "moves to where it is change nothing"
    );
    assert_eq!(
        t.move_to(a, At::Before(stranger)),
        Err(NodeError::NotASibling)
    );
    assert_eq!(t.move_to(root, At::After(other)), Ok(()), "roots move too");
    assert_eq!(t.roots().iter().collect::<Vec<_>>(), [other, root]);
    assert_eq!(kids(&t, root), [c, a, b]);
}

#[test]
fn unmount_removes_the_subtree_children_first_and_leaves_its_parent_s_slots() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let a = t.mount(Some(root), At::End, spec()).unwrap();
    let b = t.mount(Some(root), At::End, spec()).unwrap();
    let c = t.mount(Some(root), At::End, spec()).unwrap();
    let b1 = t.mount(Some(b), At::End, spec()).unwrap();
    let b2 = t.mount(Some(b), At::End, spec()).unwrap();
    let b11 = t.mount(Some(b1), At::End, spec()).unwrap();
    let mut gone = Vec::new();
    assert_eq!(t.unmount(b, |u| gone.push(u.id)), Ok(4));
    assert_eq!(gone, [b11, b1, b2, b]);
    assert_eq!(kids(&t, root), [a, c]);
    assert_eq!(t.children(root).unwrap().len(), 2);
    assert_eq!(t.node(a).unwrap().next_sibling(), Some(c));
    assert_eq!(t.node(c).unwrap().prev_sibling(), Some(a));
    for id in gone {
        assert!(!t.contains(id));
        assert!(t.node(id).is_none());
    }
    assert_eq!(t.len(), 3);
    assert_eq!(t.unmount(b, |_| ()), Err(NodeError::Stale));
    // The first and the last child too.
    t.unmount(a, |_| ()).unwrap();
    t.unmount(c, |_| ()).unwrap();
    let slots = t.children(root).unwrap();
    assert!(slots.is_empty());
    assert_eq!((slots.first(), slots.last()), (None, None));
    t.unmount(root, |_| ()).unwrap();
    assert!(t.is_empty() && t.roots().is_empty());
}

#[test]
fn a_reused_slot_never_answers_to_its_old_id() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let old = t.mount(Some(root), At::End, spec()).unwrap();
    let keep = t.mount(Some(root), At::End, spec()).unwrap();
    t.unmount(old, |_| ()).unwrap();
    let new = t
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(7)))
        .unwrap();
    assert_eq!(new.index(), old.index(), "the slot is reused");
    assert!(new.generation() > old.generation());
    assert_ne!(new, old);
    assert!(t.node(old).is_none());
    assert_eq!(t.set_flags(old, NodeFlags::KEYS), Err(NodeError::Stale));
    assert_eq!(
        t.set_lanes(old, LaneBits::from_bits(1)),
        Err(NodeError::Stale)
    );
    assert_eq!(
        t.set_reserve(old, RecordReserve::NONE),
        Err(NodeError::Stale)
    );
    assert_eq!(t.set_rows(old, 1), Err(NodeError::Stale));
    assert!(t.lanes_mut(old).is_none());
    assert_eq!(t.move_to(old, At::Start), Err(NodeError::Stale));
    assert_eq!(
        t.move_to(keep, At::Before(old)),
        Err(NodeError::StaleAnchor)
    );
    assert_eq!(
        t.mount(Some(old), At::End, spec()),
        Err(NodeError::StaleParent)
    );
    assert_eq!(
        t.mount(Some(root), At::After(old), spec()),
        Err(NodeError::StaleAnchor)
    );
    assert!(t.children(old).is_none() && t.preorder(old).is_none());
    assert_eq!(t.ancestors(old).count(), 0);
    assert_eq!(t.unmount(old, |_| ()), Err(NodeError::Stale));
    assert!(t.contains(new), "no refused call touched the new node");
    assert_eq!(t.node(new).unwrap().kind(), NodeKind::new(7));
    assert_eq!(t.node(new).unwrap().flags(), NodeFlags::NONE);
    assert_eq!(kids(&t, root), [keep, new]);
    assert_eq!((t.len(), t.slots()), (3, 3));
}

#[test]
fn a_refused_mount_changes_nothing() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let too_many = MountSpec {
        rows: MAX_NODE_ROWS + 1,
        ..spec()
    };
    assert_eq!(
        t.mount(Some(root), At::End, too_many),
        Err(NodeError::TooManyRows { asked: 65 })
    );
    // The one row is the root's origin row.
    assert_eq!((t.len(), t.slots(), t.row_slots()), (1, 1, 1));
}

#[test]
fn depth_stops_at_its_largest_value() {
    let mut t = NodeTable::new();
    let mut deepest = t.mount(None, At::End, spec()).unwrap();
    for _ in 0..u16::MAX {
        deepest = t.mount(Some(deepest), At::End, spec()).unwrap();
    }
    assert_eq!(t.node(deepest).unwrap().depth(), u16::MAX);
    assert_eq!(
        t.mount(Some(deepest), At::End, spec()),
        Err(NodeError::DepthOverflow)
    );
    assert_eq!(t.ancestors(deepest).count(), 65_536);
    // The whole chain unmounts without a stack.
    let root = t.roots().first().unwrap();
    assert_eq!(t.unmount(root, |_| ()), Ok(65_536));
}

#[test]
fn rows_are_freed_on_unmount_and_reused_with_new_generations() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let with = |rows| MountSpec { rows, ..spec() };
    let a = t.mount(Some(root), At::End, with(3)).unwrap();
    let b = t.mount(Some(root), At::End, with(1)).unwrap();
    let a_rows = t.node(a).unwrap().rows();
    let b_rows = t.node(b).unwrap().rows();
    assert_eq!((a_rows.len(), b_rows.len()), (3, 1));
    let indices: Vec<u32> = a_rows
        .iter()
        .chain(b_rows.iter())
        .map(|p| p.index())
        .collect();
    assert_eq!(indices, [1, 2, 3, 4], "row 0 is the root's origin row");
    let mut freed = NodeRows::EMPTY;
    t.unmount(a, |u| freed = u.rows).unwrap();
    assert_eq!(freed, a_rows, "the owner learns which rows to clear");
    assert_eq!(t.live_rows(), 2);
    let c = t.mount(Some(root), At::End, with(3)).unwrap();
    let c_rows = t.node(c).unwrap().rows();
    for (old, new) in a_rows.iter().zip(c_rows.iter()) {
        assert_eq!(old.index(), new.index());
        assert!(new.generation() > old.generation());
    }
    assert_eq!((t.live_rows(), t.row_slots()), (5, 5));
    // A new count replaces the block; the old one is free for reuse.
    let old = t.set_rows(c, 2).unwrap();
    assert_eq!(old, c_rows);
    assert_eq!(t.node(c).unwrap().rows().len(), 2);
    assert_eq!((t.live_rows(), t.row_slots()), (4, 7));
    assert_eq!(t.set_rows(c, 65), Err(NodeError::TooManyRows { asked: 65 }));
    assert_eq!(t.node(c).unwrap().rows().len(), 2, "kept on an error");
}

#[test]
fn reserves_are_summed_over_live_nodes() {
    let mut t = NodeTable::new();
    let quads = RecordReserve::NONE.records(KindId::Quad, 10);
    let text = RecordReserve::NONE.glyph_run(40);
    let root = t
        .mount(
            None,
            At::End,
            MountSpec {
                reserve: quads,
                ..spec()
            },
        )
        .unwrap();
    let cell = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                reserve: text,
                ..spec()
            },
        )
        .unwrap();
    let totals = t.reserve_totals();
    assert_eq!(totals.record_bytes, 10 * 48 + 40 * 32);
    assert_eq!((totals.runs, totals.glyphs, totals.given_runs), (2, 40, 1));
    let wider = RecordReserve::NONE.glyph_run(60);
    assert_eq!(t.set_reserve(cell, wider), Ok(text));
    assert_eq!(t.reserve_totals().glyphs, 60);
    assert_eq!(t.node(cell).unwrap().reserve(), wider);
    t.unmount(cell, |_| ()).unwrap();
    assert_eq!(t.reserve_totals().record_bytes, 10 * 48);
    assert_eq!(
        t.largest_reserve().glyphs(),
        60,
        "the largest never shrinks"
    );
    t.unmount(root, |_| ()).unwrap();
    assert_eq!(t.reserve_totals(), ReserveTotals::default());
}

#[test]
fn keys_bubble_along_the_ancestors_to_key_handlers() {
    let mut t = NodeTable::new();
    let form = t
        .mount(
            None,
            At::End,
            MountSpec {
                flags: NodeFlags::KEYS,
                ..spec()
            },
        )
        .unwrap();
    let row = t.mount(Some(form), At::End, spec()).unwrap();
    let field = MountSpec {
        flags: NodeFlags::FOCUSABLE | NodeFlags::KEYS,
        ..spec()
    };
    let name = t.mount(Some(row), At::End, field).unwrap();
    let note = t.mount(Some(row), At::End, field).unwrap();
    let route: Vec<_> = t
        .ancestors(name)
        .filter(|&id| t.node(id).unwrap().flags().contains(NodeFlags::KEYS))
        .collect();
    assert_eq!(route, [name, form]);
    let focus_order: Vec<_> = t
        .preorder(form)
        .unwrap()
        .filter(|&id| t.node(id).unwrap().flags().contains(NodeFlags::FOCUSABLE))
        .collect();
    assert_eq!(focus_order, [name, note]);
    assert_eq!(t.set_flags(note, NodeFlags::KEYS), Ok(field.flags));
    let focusable = |t: &NodeTable| {
        t.preorder(form)
            .unwrap()
            .filter(|&id| t.node(id).unwrap().flags().contains(NodeFlags::FOCUSABLE))
            .count()
    };
    assert_eq!(focusable(&t), 1);
}

/// The flags fixed at mount. A table root, a segment root and an overlay
/// segment get ORIGIN and an origin row; a segment gives PAINTS; overlay
/// is inherited and ORIGIN is not; ORIGIN or PAINTS named in the spec's
/// flags are dropped; WAKES comes from the spec alone; `set_flags` keeps
/// all four and sets none of them.
#[test]
fn fixed_flags_come_from_the_mount_and_set_flags_keeps_them() {
    let mut t = NodeTable::new();
    let fixed = NodeFlags::OVERLAY | NodeFlags::ORIGIN | NodeFlags::PAINTS;
    assert_eq!(
        fixed
            | NodeFlags::WAKES
            | NodeFlags::WALL
            | NodeFlags::MODAL
            | NodeFlags::HOTKEYS
            | NodeFlags::FOCUS_SCOPE
            | NodeFlags::IN_SCOPE,
        NodeFlags::AT_MOUNT
    );
    let flags = |t: &NodeTable, id| t.node(id).unwrap().flags();
    let segment = |overlay, root| spec().segment(SegmentSpec { overlay, root });
    let root = t.mount(None, At::End, spec()).unwrap();
    assert_eq!(flags(&t, root), NodeFlags::ORIGIN, "every table root");
    let plain = t.mount(Some(root), At::End, spec()).unwrap();
    assert_eq!(flags(&t, plain), NodeFlags::NONE);
    let asks = MountSpec {
        flags: NodeFlags::ORIGIN | NodeFlags::PAINTS | NodeFlags::KEYS,
        ..spec()
    };
    let asked = t.mount(Some(root), At::End, asks).unwrap();
    assert_eq!(
        flags(&t, asked),
        NodeFlags::KEYS,
        "only a segment gives them"
    );
    let leaf = t.mount(Some(root), At::End, segment(false, false)).unwrap();
    assert_eq!(flags(&t, leaf), NodeFlags::PAINTS);
    let scroll = t.mount(Some(root), At::End, segment(false, true)).unwrap();
    assert_eq!(flags(&t, scroll), NodeFlags::ORIGIN | NodeFlags::PAINTS);
    let overlay = t.mount(Some(root), At::End, segment(true, false)).unwrap();
    assert_eq!(flags(&t, overlay), fixed, "an overlay segment is a root");
    let inside = t.mount(Some(overlay), At::End, spec()).unwrap();
    assert_eq!(flags(&t, inside), NodeFlags::OVERLAY, "inherited; no root");
    let deeper = t
        .mount(Some(inside), At::End, segment(false, false))
        .unwrap();
    assert_eq!(flags(&t, deeper), NodeFlags::OVERLAY | NodeFlags::PAINTS);
    let flagged = MountSpec {
        flags: NodeFlags::OVERLAY,
        ..spec()
    };
    let by_flag = t.mount(Some(root), At::End, flagged).unwrap();
    assert_eq!(
        flags(&t, by_flag),
        NodeFlags::OVERLAY,
        "no segment, no root"
    );
    let below = t.mount(Some(by_flag), At::End, spec()).unwrap();
    assert_eq!(flags(&t, below), NodeFlags::OVERLAY);
    assert_eq!(t.set_flags(overlay, NodeFlags::FOCUSABLE), Ok(fixed));
    assert_eq!(flags(&t, overlay), fixed | NodeFlags::FOCUSABLE);
    assert_eq!(
        t.set_flags(plain, NodeFlags::AT_MOUNT | NodeFlags::KEYS),
        Ok(NodeFlags::NONE)
    );
    assert_eq!(flags(&t, plain), NodeFlags::KEYS, "nor set by it");
    let waking = MountSpec {
        flags: NodeFlags::WAKES,
        ..segment(false, false)
    };
    let waker = t.mount(Some(root), At::End, waking).unwrap();
    assert_eq!(flags(&t, waker), NodeFlags::WAKES | NodeFlags::PAINTS);
    assert_eq!(
        t.set_flags(waker, NodeFlags::KEYS),
        Ok(NodeFlags::WAKES | NodeFlags::PAINTS)
    );
    assert_eq!(
        flags(&t, waker),
        NodeFlags::WAKES | NodeFlags::PAINTS | NodeFlags::KEYS,
        "kept: its wake entry is reserved at mount"
    );
    let wall_spec = MountSpec {
        flags: NodeFlags::WALL,
        ..segment(false, false)
    };
    let wall = t.mount(Some(root), At::End, wall_spec).unwrap();
    assert_eq!(
        flags(&t, wall),
        NodeFlags::WALL | NodeFlags::WAKES | NodeFlags::PAINTS,
        "WALL implies WAKES at mount"
    );
    assert_eq!(
        t.set_flags(wall, NodeFlags::KEYS),
        Ok(NodeFlags::WALL | NodeFlags::WAKES | NodeFlags::PAINTS)
    );
    assert_eq!(
        flags(&t, wall),
        NodeFlags::WALL | NodeFlags::WAKES | NodeFlags::PAINTS | NodeFlags::KEYS,
        "set_flags keeps WALL and WAKES"
    );
    // CLICK_FOCUS (1<<16) and BLUR_OUTSIDE (1<<17) are dynamic (not AT_MOUNT).
    assert_eq!(NodeFlags::CLICK_FOCUS.bits(), 1 << 16);
    assert_eq!(NodeFlags::BLUR_OUTSIDE.bits(), 1 << 17);
    assert!(!NodeFlags::AT_MOUNT.contains(NodeFlags::CLICK_FOCUS));
    assert!(!NodeFlags::AT_MOUNT.contains(NodeFlags::BLUR_OUTSIDE));
    t.set_flags(
        plain,
        NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS | NodeFlags::BLUR_OUTSIDE,
    )
    .unwrap();
    assert_eq!(
        flags(&t, plain),
        NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS | NodeFlags::BLUR_OUTSIDE
    );
    t.set_flags(plain, NodeFlags::FOCUSABLE).unwrap();
    assert_eq!(flags(&t, plain), NodeFlags::FOCUSABLE);
    for id in [
        root, plain, asked, leaf, scroll, overlay, inside, deeper, by_flag, below, waker, wall,
    ] {
        let node = t.node(id).unwrap();
        assert_eq!(
            node.origin_row().is_some(),
            node.flags().contains(NodeFlags::ORIGIN),
            "{id:?}: an origin row exactly when ORIGIN"
        );
    }
}

/// An origin row is a one-row block of its own: outside the declared rows,
/// untouched by `set_rows`, reported and freed at unmount, and reused with
/// a new generation.
#[test]
fn origin_rows_are_their_own_block_for_the_nodes_life() {
    let mut t = NodeTable::new();
    let root = t
        .mount(None, At::End, MountSpec { rows: 2, ..spec() })
        .unwrap();
    let origin = t.node(root).unwrap().origin_row().unwrap();
    let rows = t.node(root).unwrap().rows();
    assert!(rows.iter().all(|row| row.index() != origin.index()));
    assert_eq!(t.live_rows(), 3);
    let inner = spec().segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    let child = t.mount(Some(root), At::End, inner).unwrap();
    let child_origin = t.node(child).unwrap().origin_row().unwrap();
    t.set_rows(child, 4).unwrap();
    assert_eq!(t.node(child).unwrap().origin_row(), Some(child_origin));
    assert_eq!(t.live_rows(), 8);
    let mut gone = Vec::new();
    t.unmount(root, |u| gone.push((u.id, u.origin))).unwrap();
    assert_eq!(gone, [(child, Some(child_origin)), (root, Some(origin))]);
    assert_eq!(t.live_rows(), 0);
    let again = t.mount(None, At::End, spec()).unwrap();
    let reused = t.node(again).unwrap().origin_row().unwrap();
    assert!(
        [origin, child_origin]
            .iter()
            .any(|old| old.index() == reused.index() && reused.generation() > old.generation()),
        "{reused:?} reuses a freed origin row with a new generation"
    );
}

/// A mount whose origin row does not fit is refused, and the block it took
/// for its declared rows is freed for the next mount.
#[test]
fn an_origin_row_past_the_row_space_refuses_the_mount_and_frees_its_rows() {
    let mut t = NodeTable::new();
    // Rows 0 to 2: the root's row and origin row, and one more.
    t.rows_mut_for_test().set_limit_for_test(2);
    let one = MountSpec { rows: 1, ..spec() };
    let root = t.mount(None, At::End, one).unwrap();
    assert_eq!((t.live_rows(), t.row_slots()), (2, 2));
    let inner = one.segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    assert_eq!(
        t.mount(Some(root), At::End, inner),
        Err(NodeError::RowsFull)
    );
    assert_eq!((t.len(), t.live_rows(), t.row_slots()), (1, 2, 3));
    let plain = t.mount(Some(root), At::End, one).unwrap();
    assert_eq!(
        t.node(plain).unwrap().rows().get(0).unwrap().index(),
        2,
        "the refused mount's block serves the next"
    );
}

#[test]
fn preorder_walks_a_subtree_and_stops_at_its_root() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let a = t.mount(Some(root), At::End, spec()).unwrap();
    let a1 = t.mount(Some(a), At::End, spec()).unwrap();
    let a2 = t.mount(Some(a), At::End, spec()).unwrap();
    let a21 = t.mount(Some(a2), At::End, spec()).unwrap();
    let b = t.mount(Some(root), At::End, spec()).unwrap();
    let other_root = t.mount(None, At::End, spec()).unwrap();
    let all: Vec<_> = t.preorder(root).unwrap().collect();
    assert_eq!(all, [root, a, a1, a2, a21, b]);
    let sub: Vec<_> = t.preorder(a).unwrap().collect();
    assert_eq!(sub, [a, a1, a2, a21], "not its sibling b");
    assert_eq!(t.preorder(a21).unwrap().collect::<Vec<_>>(), [a21]);
    assert_eq!(t.preorder(other_root).unwrap().count(), 1);
    assert_eq!(t.ancestors(a21).collect::<Vec<_>>(), [a21, a2, a, root]);
}

#[test]
fn lane_bits_start_empty_and_are_set_in_place() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    assert!(t.node(root).unwrap().lanes().is_empty());
    t.lanes_mut(root)
        .unwrap()
        .insert(LaneBits::from_bits(0b101));
    assert_eq!(
        t.set_lanes(root, LaneBits::NONE),
        Ok(LaneBits::from_bits(0b101))
    );
    t.lanes_mut(root).unwrap().insert(LaneBits::from_bits(0b10));
    t.unmount(root, |_| ()).unwrap();
    let again = t.mount(None, At::End, spec()).unwrap();
    assert_eq!(again.index(), root.index());
    assert!(
        t.node(again).unwrap().lanes().is_empty(),
        "not the last occupant's"
    );
}

#[test]
fn a_slot_and_a_row_block_at_their_last_generation_are_retired() {
    let mut t = NodeTable::new();
    let root = t
        .mount(None, At::End, MountSpec { rows: 2, ..spec() })
        .unwrap();
    t.ids_mut_for_test()
        .set_generation_for_test(root.index(), u32::MAX);
    t.rows_mut_for_test().set_generation_for_test(0, u32::MAX);
    let last = t.id_at(root.index()).unwrap();
    assert_eq!(last.generation(), u32::MAX);
    t.unmount(last, |_| ()).unwrap();
    assert_eq!((t.retired(), t.retired_rows()), (1, 2));
    let next = t
        .mount(None, At::End, MountSpec { rows: 2, ..spec() })
        .unwrap();
    assert_eq!(next.index(), 1, "the retired slot is never reused");
    // Rows 0 and 1 are retired; the old origin row (2) serves again.
    assert_eq!(t.node(next).unwrap().rows().get(0).unwrap().index(), 3);
    assert_eq!(t.node(next).unwrap().origin_row().unwrap().index(), 2);
    assert_eq!(t.id_at(0), None);
}

#[test]
fn a_mount_anchored_outside_its_parent_is_refused() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let other = t.mount(None, At::End, spec()).unwrap();
    let child = t.mount(Some(root), At::End, spec()).unwrap();
    let stranger = t.mount(Some(other), At::End, spec()).unwrap();
    let with_rows = MountSpec { rows: 2, ..spec() };
    assert_eq!(
        t.mount(Some(root), At::Before(stranger), with_rows),
        Err(NodeError::NotASibling)
    );
    assert_eq!(
        t.mount(None, At::After(child), with_rows),
        Err(NodeError::NotASibling),
        "a root is placed among the roots only"
    );
    assert_eq!(
        t.mount(Some(child), At::After(root), with_rows),
        Err(NodeError::NotASibling)
    );
    assert_eq!(
        (t.len(), t.slots(), t.row_slots()),
        (4, 4, 2),
        "the two roots' origin rows"
    );
    assert_eq!(kids(&t, root), [child]);
    let first = t.mount(None, At::Before(root), spec()).unwrap();
    assert_eq!(t.roots().iter().collect::<Vec<_>>(), [first, root, other]);
}

#[test]
fn siblings_iterate_from_both_ends_until_they_meet() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let all: Vec<_> = (0..5)
        .map(|_| t.mount(Some(root), At::End, spec()).unwrap())
        .collect();
    let mut it = t.children(root).unwrap().iter();
    assert_eq!(it.len(), 5);
    assert_eq!(it.next(), Some(all[0]));
    assert_eq!(it.next_back(), Some(all[4]));
    assert_eq!(it.next(), Some(all[1]));
    assert_eq!(it.next_back(), Some(all[3]));
    assert_eq!(it.len(), 1);
    assert_eq!(it.next_back(), Some(all[2]));
    assert_eq!((it.len(), it.next(), it.next_back()), (0, None, None));
    assert_eq!(it.next(), None, "fused");
}

#[test]
fn a_full_row_space_refuses_a_mount_and_a_new_row_count() {
    let mut t = NodeTable::new();
    // Rows 0 to 3: two for the root's block, one for its origin row, one
    // spare.
    t.rows_mut_for_test().set_limit_for_test(3);
    let with = |rows| MountSpec { rows, ..spec() };
    let root = t.mount(None, At::End, with(2)).unwrap();
    assert_eq!(
        t.mount(Some(root), At::End, with(2)),
        Err(NodeError::RowsFull)
    );
    assert_eq!((t.len(), t.slots(), t.row_slots()), (1, 1, 3));
    assert_eq!(t.set_rows(root, 3), Err(NodeError::RowsFull));
    assert_eq!(t.node(root).unwrap().rows().len(), 2, "kept on an error");
    let one = t.mount(Some(root), At::End, with(1)).unwrap();
    assert_eq!(t.node(one).unwrap().rows().get(0).unwrap().index(), 3);
    assert_eq!(
        t.mount(Some(root), At::End, with(1)),
        Err(NodeError::RowsFull)
    );
    t.unmount(one, |_| ()).unwrap();
    let again = t.mount(Some(root), At::End, with(1)).unwrap();
    assert_eq!(
        t.node(again).unwrap().rows().get(0).unwrap().index(),
        3,
        "a freed block still serves at the limit"
    );
}

#[test]
fn a_panicking_unmount_callback_still_removes_the_whole_subtree() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let a = t.mount(Some(root), At::End, spec()).unwrap();
    let b = t
        .mount(Some(root), At::End, MountSpec { rows: 3, ..spec() })
        .unwrap();
    let c = t.mount(Some(root), At::End, spec()).unwrap();
    let b1 = t
        .mount(Some(b), At::End, MountSpec { rows: 1, ..spec() })
        .unwrap();
    let b2 = t.mount(Some(b), At::End, spec()).unwrap();
    let b11 = t.mount(Some(b1), At::End, spec()).unwrap();
    let mut seen = Vec::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        t.unmount(b, |gone| {
            seen.push(gone.id);
            assert!(seen.len() < 2, "the callback fails part way");
        })
    }));
    assert!(result.is_err());
    assert_eq!(seen, [b11, b1], "reported up to the panic");
    assert_eq!(kids(&t, root), [a, c]);
    for id in [b, b1, b2, b11] {
        assert!(!t.contains(id), "{id:?} is freed");
    }
    assert_eq!((t.len(), t.live_rows()), (3, 1), "the root's origin row");
    assert_eq!(t.preorder(root).unwrap().collect::<Vec<_>>(), [root, a, c]);
    // The freed slots are all reusable.
    for _ in 0..4 {
        t.mount(Some(a), At::End, spec()).unwrap();
    }
    assert_eq!((t.len(), t.slots()), (7, 7));
}

#[test]
fn nodes_and_lane_bits_read_by_slot_index() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let child = t.mount(Some(root), At::End, spec()).unwrap();
    assert_eq!(t.node_at(child.index()).unwrap().id(), child);
    assert_eq!(t.node_at(child.index()).unwrap().parent(), Some(root));
    t.lanes_at_mut(child.index())
        .unwrap()
        .insert(LaneBits::from_bits(0b100));
    assert_eq!(t.node(child).unwrap().lanes(), LaneBits::from_bits(0b100));
    t.unmount(child, |_| ()).unwrap();
    assert!(t.node_at(child.index()).is_none());
    assert!(t.lanes_at_mut(child.index()).is_none());
    assert!(t.node_at(99).is_none() && t.lanes_at_mut(99).is_none());
}

#[test]
fn the_table_crosses_threads() {
    const fn send_sync<T: Send + Sync>() {}
    send_sync::<NodeTable>();
    send_sync::<NodeId>();
}

/// Every node in the whole table's tree order: the roots in order, each
/// subtree in pre-order.
fn tree_order(t: &NodeTable) -> Vec<NodeId> {
    t.roots()
        .iter()
        .flat_map(|root| t.preorder(root).unwrap())
        .collect()
}

/// Check the labels: those given rise strictly along tree order, and an
/// unlabelled node's subtree is unlabelled. Returns how many are not
/// labelled yet.
fn check_labels(t: &NodeTable) -> usize {
    let mut last = 0;
    let mut unlabelled = 0;
    for id in tree_order(t) {
        let node = t.node(id).unwrap();
        match node.label() {
            Some(label) => {
                assert!(label > last, "{id:?}'s label {label} is not past {last}");
                last = label;
                let parent = node.parent().map(|p| t.node(p).unwrap().label());
                assert_ne!(
                    parent,
                    Some(None),
                    "{id:?} is labelled under an unlabelled parent"
                );
            }
            None => unlabelled += 1,
        }
    }
    unlabelled
}

/// Label the table; returns the nodes `label_pending` reported as placed
/// (new or moved), and checks every other report is a kept place.
fn label(t: &mut NodeTable) -> Vec<(NodeId, u64)> {
    let mut given = Vec::new();
    t.label_pending(|id, label, change| match change {
        LabelChange::Placed => given.push((id, label)),
        LabelChange::Kept => {}
    });
    assert!(!t.labels_pending());
    assert_eq!(check_labels(t), 0, "every node is labelled");
    given
}

#[test]
fn labels_rise_along_tree_order_across_roots() {
    let mut t = NodeTable::new();
    let a = t.mount(None, At::End, spec()).unwrap();
    let b = t.mount(None, At::End, spec()).unwrap();
    let a1 = t.mount(Some(a), At::End, spec()).unwrap();
    let b1 = t.mount(Some(b), At::End, spec()).unwrap();
    let a0 = t.mount(Some(a), At::Start, spec()).unwrap();
    assert!(t.labels_pending());
    assert_eq!(check_labels(&t), 5, "nothing is labelled at mount");
    let given = label(&mut t);
    let order = [a, a0, a1, b, b1];
    assert_eq!(tree_order(&t), order);
    let mut reported: Vec<_> = given.iter().map(|&(id, _)| id).collect();
    reported.sort_by_key(|id| id.index());
    let mut want = order.to_vec();
    want.sort_by_key(|id| id.index());
    assert_eq!(reported, want, "each node reported once");
    for (id, label) in given {
        assert_eq!(t.node(id).unwrap().label(), Some(label));
    }
    // Past the last label, nodes are END_STEP apart.
    let labels: Vec<u64> = order
        .iter()
        .map(|&id| t.node(id).unwrap().label().unwrap())
        .collect();
    assert!(
        labels.windows(2).all(|w| w[1] - w[0] == END_STEP),
        "{labels:?}"
    );
    assert_eq!(label(&mut t), [], "a second call labels nothing");
    let stats = t.order_stats();
    assert_eq!(
        (stats.labelled, stats.relabelled, stats.respreads),
        (5, 0, 0)
    );
}

/// Mount `fanout` children under each of `parents`, a level at a time as
/// Build does (shallowest first); returns the deepest level.
fn mount_levels(t: &mut NodeTable, parents: &[NodeId], fanout: usize, levels: usize) -> usize {
    let mut level = parents.to_vec();
    let mut mounted = 0;
    for _ in 0..levels {
        let mut next = Vec::new();
        for &parent in &level {
            for _ in 0..fanout {
                next.push(t.mount(Some(parent), At::End, spec()).unwrap());
            }
        }
        mounted += next.len();
        level = next;
    }
    mounted
}

#[test]
fn a_tree_mounted_level_by_level_mid_tree_relabels_no_node() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let left = t.mount(Some(root), At::End, spec()).unwrap();
    let right = t.mount(Some(root), At::End, spec()).unwrap();
    t.mount(Some(right), At::End, spec()).unwrap();
    label(&mut t);
    let before = t.order_stats();
    // 10 + 100 + 1,000 nodes, four levels deep, between `left` and
    // `right`.
    let mounted = mount_levels(&mut t, &[left], 10, 3);
    assert_eq!(mounted, 1_110);
    let given = label(&mut t);
    assert_eq!(given.len(), mounted, "only the new nodes are labelled");
    let stats = t.order_stats();
    assert_eq!(
        stats.relabelled, before.relabelled,
        "no existing node moved"
    );
    assert_eq!(stats.respreads, before.respreads);
    // The first frame of a deep tree, at the end of the order.
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let mounted = mount_levels(&mut t, &[root], 4, 6);
    assert_eq!(label(&mut t).len(), mounted + 1);
    assert_eq!(t.order_stats().respreads, 0);
}

#[test]
fn a_moved_subtree_is_labelled_again_in_its_new_place() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let [a, b, c] = [(); 3].map(|()| t.mount(Some(root), At::End, spec()).unwrap());
    let a1 = t.mount(Some(a), At::End, spec()).unwrap();
    let a11 = t.mount(Some(a1), At::End, spec()).unwrap();
    let c1 = t.mount(Some(c), At::End, spec()).unwrap();
    label(&mut t);
    t.move_to(a, At::After(c)).unwrap();
    for id in [a, a1, a11] {
        assert_eq!(
            t.node(id).unwrap().label(),
            None,
            "{id:?} waits for a label"
        );
    }
    assert_eq!(check_labels(&t), 3);
    let given = label(&mut t);
    let mut reported: Vec<_> = given.iter().map(|&(id, _)| id).collect();
    reported.sort_by_key(|id| id.index());
    assert_eq!(reported, [a, a1, a11], "only the moved subtree");
    assert_eq!(tree_order(&t), [root, b, c, c1, a, a1, a11]);
    // A move to where the node is, by any anchor, keeps its labels.
    let kept = t.node(a).unwrap().label();
    let first = t.node(b).unwrap().label();
    t.move_to(a, At::After(a)).unwrap();
    t.move_to(a, At::End).unwrap();
    t.move_to(a, At::After(c)).unwrap();
    t.move_to(b, At::Start).unwrap();
    t.move_to(b, At::Before(c)).unwrap();
    assert!(!t.labels_pending(), "no move changed a place");
    assert_eq!(t.node(a).unwrap().label(), kept);
    assert_eq!(t.node(b).unwrap().label(), first);
    // A node moved twice before it is labelled is labelled once.
    t.move_to(b, At::End).unwrap();
    t.move_to(b, At::Start).unwrap();
    assert_eq!(label(&mut t).len(), 1);
    assert_eq!(t.order_stats().relabelled, 0);
}

#[test]
fn a_pending_node_unmounted_before_it_is_labelled_is_skipped() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    label(&mut t);
    let gone = t.mount(Some(root), At::End, spec()).unwrap();
    t.mount(Some(gone), At::End, spec()).unwrap();
    t.unmount(gone, |_| ()).unwrap();
    // The slot is reused by a node in another place.
    let other = t.mount(Some(root), At::Start, spec()).unwrap();
    assert_eq!(other.index(), gone.index());
    let given = label(&mut t);
    assert_eq!(given.len(), 1, "{given:?}");
    assert_eq!(given[0].0, other);
}

/// Insert `count` nodes, one a frame, all at one point of the order (after
/// `anchor`, before its next sibling); returns the most labels one frame
/// gave and how many frames gave more than 1,000.
fn insert_at_one_point(t: &mut NodeTable, anchor: NodeId, count: usize) -> (usize, usize) {
    let parent = t.node(anchor).unwrap().parent();
    let mut most = 0;
    let mut big = 0;
    for done in 0..count {
        t.mount(parent, At::After(anchor), spec()).unwrap();
        let mut given = 0;
        t.label_pending(|_, _, _| given += 1);
        most = most.max(given);
        big += usize::from(given > 1_000);
        if done % 10_000 == 0 {
            assert_eq!(check_labels(t), 0);
        }
    }
    assert_eq!(check_labels(t), 0);
    (most, big)
}

#[test]
fn inserts_at_one_point_respread_small_windows() {
    const INSERTS: usize = 100_000;
    let mut t = NodeTable::with_capacity(INSERTS + 8, 0);
    let root = t.mount(None, At::End, spec()).unwrap();
    let first = t.mount(Some(root), At::End, spec()).unwrap();
    let last = t.mount(Some(root), At::End, spec()).unwrap();
    t.mount(Some(last), At::End, spec()).unwrap();
    label(&mut t);
    let (most, big) = insert_at_one_point(&mut t, first, INSERTS);
    let stats = t.order_stats();
    let per_insert = stats.relabelled as f64 / INSERTS as f64;
    println!(
        "{INSERTS} inserts at one point: {stats:?}, {per_insert:.2} relabels per insert, \
         at most {most} labels in one frame, {big} frames over 1,000"
    );
    assert!(stats.respreads > 0, "the gap ran out: {stats:?}");
    // Amortized O(log n), measured 10.5; a rare respread takes most of
    // the run (measured 67,005 nodes once, and 107 frames over 1,000).
    assert!(per_insert < 16.0, "{per_insert:.2} relabels per insert");
    assert!(big < 250, "{big} frames gave more than 1,000 labels");
    assert!(most < 80_000, "{most} labels in one frame");
    assert_eq!(t.len(), INSERTS + 4);
}

#[test]
fn prepends_to_the_roots_respread_too() {
    const INSERTS: usize = 20_000;
    let mut t = NodeTable::new();
    let mut first = t.mount(None, At::End, spec()).unwrap();
    label(&mut t);
    for _ in 0..INSERTS {
        first = t.mount(None, At::Before(first), spec()).unwrap();
        t.label_pending(|_, _, _| ());
    }
    assert_eq!(check_labels(&t), 0);
    assert!(t.order_stats().respreads > 0);
}

#[test]
fn the_table_refuses_a_mount_past_its_cap() {
    assert_eq!(NodeTable::MAX_NODES, kui_records::SegmentId::MAX_INDEX + 1);
    assert_eq!(NodeTable::MAX_NODES, 1 << 24);
    let mut t = NodeTable::new();
    t.set_max_slots_for_test(3);
    let root = t.mount(None, At::End, spec()).unwrap();
    let a = t.mount(Some(root), At::End, spec()).unwrap();
    t.mount(Some(root), At::End, spec()).unwrap();
    assert_eq!(t.mount(Some(root), At::End, spec()), Err(NodeError::Full));
    assert_eq!(
        (t.len(), t.slots()),
        (3, 3),
        "a refused mount changes nothing"
    );
    t.unmount(a, |_| ()).unwrap();
    let again = t.mount(Some(root), At::End, spec()).unwrap();
    assert_eq!(
        again.index(),
        a.index(),
        "a freed slot below the cap is reused"
    );
    assert_eq!(t.mount(None, At::End, spec()), Err(NodeError::Full));
}

#[test]
fn appends_at_the_top_of_the_label_space_respread_below_it() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let last = t.mount(Some(root), At::End, spec()).unwrap();
    label(&mut t);
    // Planted: the last node of the order sits 3 below the top.
    t.label[last.index() as usize] = u64::MAX - 3;
    for _ in 0..10 {
        t.mount(Some(root), At::End, spec()).unwrap();
    }
    assert_eq!(label(&mut t).len(), 10);
    assert!(
        t.order_stats().respreads > 0,
        "3 labels cannot take 10 nodes"
    );
    assert_eq!(
        t.node(last).unwrap().label().map(|l| l < u64::MAX - 3),
        Some(true)
    );
    // One more past the top, alone.
    let top = t.mount(None, At::End, spec()).unwrap();
    label(&mut t);
    assert!(t.node(top).unwrap().label().is_some());
}

/// A virtual list of `rows` rows of a row node and `kids` children,
/// scrolled up one row a frame for `frames` frames: a row mounted at the
/// start (row first, then its children, as Build does), the last row
/// unmounted. Returns (frames whose labelling relabelled unmoved nodes,
/// unmoved nodes relabelled, the most in one frame).
fn scroll_up(rows: usize, kids: usize, frames: usize) -> (usize, u64, u64) {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let list = t.mount(Some(root), At::End, spec()).unwrap();
    t.mount(Some(root), At::End, spec()).unwrap();
    for _ in 0..rows {
        let row = t.mount(Some(list), At::End, spec()).unwrap();
        for _ in 0..kids {
            t.mount(Some(row), At::End, spec()).unwrap();
        }
    }
    label(&mut t);
    let (mut busy, mut kept_total, mut most) = (0, 0, 0);
    for frame in 0..frames {
        let row = t.mount(Some(list), At::Start, spec()).unwrap();
        for _ in 0..kids {
            t.mount(Some(row), At::End, spec()).unwrap();
        }
        let bottom = t.children(list).unwrap().last().unwrap();
        t.unmount(bottom, |_| ()).unwrap();
        let (mut placed, mut kept) = (0, 0_u64);
        t.label_pending(|_, _, change| match change {
            LabelChange::Placed => placed += 1,
            LabelChange::Kept => kept += 1,
        });
        assert_eq!(
            placed,
            kids + 1,
            "frame {frame}: only the new row is placed"
        );
        busy += usize::from(kept > 0);
        kept_total += kept;
        most = most.max(kept);
        if frame % 1_000 == 0 {
            assert_eq!(check_labels(&t), 0);
        }
    }
    assert_eq!(check_labels(&t), 0);
    (busy, kept_total, most)
}

#[test]
fn a_scrolled_list_respreads_routinely_and_reports_kept_places() {
    const FRAMES: usize = 20_000;
    let (busy, kept, most) = scroll_up(40, 5, FRAMES);
    let per_frame = kept as f64 / FRAMES as f64;
    println!(
        "40 rows of 6 scrolled up {FRAMES} frames: {busy} frames relabel unmoved nodes, \
         {per_frame:.1} a frame, at most {most}"
    );
    // The steady cost S7a pays in key rewrites (module doc): measured
    // about one frame in 3.5, 21 a frame, up to the whole list.
    assert!(busy > FRAMES / 10, "respreads are routine: {busy}");
    assert!(busy < FRAMES / 2, "{busy} frames");
    assert!(per_frame < 40.0, "{per_frame:.1} a frame");
    assert!(most <= 242, "at most the live nodes: {most}");
}

#[test]
fn child_row_validates_root_and_range_and_fixes_rows() {
    let mut t = NodeTable::new();
    // Table root with 1 row and child_row = Some(0) is valid (table roots have ORIGIN).
    let root_spec = MountSpec { rows: 1, ..spec() }.child_row(0);
    let root = t.mount(None, At::End, root_spec).expect("table root");
    let root_ref = t.node(root).expect("mounted");
    assert_eq!(root_ref.child_row(), root_ref.rows().get(0));

    // Non-root with child_row is refused and leaves table unchanged.
    let before = (t.len(), t.live_rows());
    let non_root = MountSpec { rows: 1, ..spec() }.child_row(0);
    assert_eq!(
        t.mount(Some(root), At::End, non_root),
        Err(NodeError::InvalidChildRow)
    );
    assert_eq!((t.len(), t.live_rows()), before);

    // Segment root with child_row out of range (0 rows or index == rows) is refused.
    let seg_root = spec().segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    assert_eq!(
        t.mount(Some(root), At::End, seg_root.child_row(0)),
        Err(NodeError::InvalidChildRow)
    );
    assert_eq!(
        t.mount(
            Some(root),
            At::End,
            MountSpec {
                rows: 2,
                ..seg_root
            }
            .child_row(2)
        ),
        Err(NodeError::InvalidChildRow)
    );
    assert_eq!((t.len(), t.live_rows()), before);

    // Valid segment root with 2 rows and child_row = Some(1).
    let scroll = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                rows: 2,
                ..seg_root
            }
            .child_row(1),
        )
        .expect("scroll container");
    let scroll_ref = t.node(scroll).expect("mounted");
    let expected_child_row = scroll_ref.rows().get(1).expect("row 1");
    assert_eq!(scroll_ref.child_row(), Some(expected_child_row));

    // set_rows on a node with child_row is refused and preserves existing rows.
    assert_eq!(t.set_rows(scroll, 2), Err(NodeError::InvalidChildRow));
    assert_eq!(t.set_rows(scroll, 0), Err(NodeError::InvalidChildRow));
    assert_eq!(
        t.node(scroll).unwrap().child_row(),
        Some(expected_child_row)
    );

    // Unmount clears child_row so slot reuse starts clean.
    let mut unmounted = Vec::new();
    t.unmount(scroll, |gone| unmounted.push(gone)).unwrap();
    assert_eq!(unmounted.len(), 1);
    assert!(unmounted[0].origin.is_some());
    assert_eq!(unmounted[0].rows.len(), 2);

    let reused = t.mount(Some(root), At::End, seg_root).expect("reused slot");
    assert_eq!(reused.index(), scroll.index());
    assert_eq!(t.node(reused).unwrap().child_row(), None);
}

#[test]
fn text_entry_flag_is_bit_11_and_dynamic() {
    assert_eq!(NodeFlags::TEXT_ENTRY.bits(), 1 << 11);
    assert!(!NodeFlags::AT_MOUNT.contains(NodeFlags::TEXT_ENTRY));

    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let child_spec = MountSpec {
        flags: NodeFlags::FOCUSABLE | NodeFlags::TEXT_ENTRY,
        ..spec()
    };
    let node = t.mount(Some(root), At::End, child_spec).unwrap();
    assert!(
        t.node(node)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    );

    t.set_flags(node, NodeFlags::FOCUSABLE).unwrap();
    assert!(
        !t.node(node)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    );

    t.set_flags(node, NodeFlags::FOCUSABLE | NodeFlags::TEXT_ENTRY)
        .unwrap();
    assert!(
        t.node(node)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    );
}

#[test]
fn text_entry_and_modal_flags_tracking() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();

    // TEXT_ENTRY is dynamic (not in AT_MOUNT) and distinct from TEXT_INPUT.
    assert!(!NodeFlags::AT_MOUNT.contains(NodeFlags::TEXT_ENTRY));
    assert_ne!(NodeFlags::TEXT_ENTRY, NodeFlags::TEXT_INPUT);
    let field = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                flags: NodeFlags::FOCUSABLE | NodeFlags::TEXT_ENTRY,
                ..spec()
            },
        )
        .unwrap();
    assert!(
        t.node(field)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    );
    t.set_flags(field, NodeFlags::FOCUSABLE).unwrap();
    assert!(
        !t.node(field)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    );
    t.set_flags(field, NodeFlags::FOCUSABLE | NodeFlags::TEXT_ENTRY)
        .unwrap();
    assert!(
        t.node(field)
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_ENTRY)
    );

    // MODAL and HOTKEYS are fixed at mount (AT_MOUNT): set_flags ignores them.
    assert!(NodeFlags::AT_MOUNT.contains(NodeFlags::MODAL));
    assert!(NodeFlags::AT_MOUNT.contains(NodeFlags::HOTKEYS));
    t.set_flags(field, NodeFlags::MODAL | NodeFlags::HOTKEYS)
        .unwrap();
    assert!(!t.node(field).unwrap().flags().contains(NodeFlags::MODAL));
    assert!(!t.node(field).unwrap().flags().contains(NodeFlags::HOTKEYS));
    assert_eq!(t.hotkey_node(), None);
    assert!(!t.has_modal());

    // MODAL root without POINTER is refused at mount.
    assert_eq!(
        t.mount(
            None,
            At::End,
            MountSpec {
                flags: NodeFlags::MODAL | NodeFlags::KEYS,
                ..spec()
            },
        ),
        Err(NodeError::ModalWithoutPointer)
    );
    assert!(!t.has_modal());
    assert_eq!(t.modal_roots(), 0);

    // Valid MODAL root tracks count, sets modal_clear_owed, and refuses clearing POINTER.
    let m1 = t
        .mount(
            None,
            At::End,
            MountSpec {
                flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
                ..spec()
            },
        )
        .unwrap();
    assert!(t.has_modal());
    assert_eq!(t.modal_roots(), 1);
    assert!(t.modal_clear_owed());
    t.clear_modal_clear_owed();
    assert!(!t.modal_clear_owed());
    assert_eq!(
        t.set_flags(m1, NodeFlags::KEYS),
        Err(NodeError::ModalWithoutPointer)
    );
    assert!(t.node(m1).unwrap().flags().contains(NodeFlags::POINTER));

    // Stacking a second MODAL root and unmounting one keeps has_modal() true.
    let m2 = t
        .mount(
            None,
            At::End,
            MountSpec {
                flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
                ..spec()
            },
        )
        .unwrap();
    assert_eq!(t.modal_roots(), 2);
    assert!(t.modal_clear_owed());
    t.unmount(m2, |_| {}).unwrap();
    assert!(t.has_modal());
    assert_eq!(t.modal_roots(), 1);
    t.unmount(m1, |_| {}).unwrap();
    assert!(!t.has_modal());
    assert_eq!(t.modal_roots(), 0);
}

#[test]
fn hotkeys_flag_and_table_tracking() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();

    // HOTKEYS tracks slot + hotkeys_preempt, clears on unmount, and allows remount.
    let h1 = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                flags: NodeFlags::HOTKEYS,
                hotkeys_preempt: true,
                ..spec()
            },
        )
        .unwrap();
    assert!(t.has_hotkeys());
    assert_eq!(t.hotkey_node(), Some(h1));
    assert!(t.hotkeys_preempt());
    t.unmount(h1, |_| {}).unwrap();
    assert!(!t.has_hotkeys());
    assert_eq!(t.hotkey_node(), None);
    assert!(!t.hotkeys_preempt());

    let h2 = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                flags: NodeFlags::HOTKEYS,
                hotkeys_preempt: false,
                ..spec()
            },
        )
        .unwrap();
    assert_eq!(t.hotkey_node(), Some(h2));
    assert!(!t.hotkeys_preempt());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "NodeFlags::MODAL is only valid on a root node")]
fn modal_on_non_root_panics_in_debug() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let _ = t.mount(
        Some(root),
        At::End,
        MountSpec {
            flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
            ..spec()
        },
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn modal_on_non_root_is_ignored_in_release() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let child = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
                ..spec()
            },
        )
        .unwrap();
    assert!(!t.node(child).unwrap().flags().contains(NodeFlags::MODAL));
    assert!(!t.has_modal());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a MODAL root should carry NodeFlags::KEYS")]
fn modal_root_without_keys_panics_in_debug() {
    let mut t = NodeTable::new();
    let _ = t.mount(
        None,
        At::End,
        MountSpec {
            flags: NodeFlags::MODAL | NodeFlags::POINTER,
            ..spec()
        },
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a window can mount at most one NodeFlags::HOTKEYS node")]
fn second_hotkeys_mount_panics_in_debug() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let hspec = MountSpec {
        flags: NodeFlags::HOTKEYS,
        ..spec()
    };
    let _ = t.mount(Some(root), At::End, hspec).unwrap();
    let _ = t.mount(Some(root), At::End, hspec);
}

/// `H`'s shape (MT-D2 §3.1): never a root.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a NodeFlags::HOTKEYS node is never a root")]
fn a_hotkeys_root_panics_in_debug() {
    let mut t = NodeTable::new();
    let _ = t.mount(
        None,
        At::End,
        MountSpec {
            flags: NodeFlags::HOTKEYS,
            ..spec()
        },
    );
}

/// `H`'s shape: never with `KEYS` or `FOCUSABLE`, at mount (each) or by a
/// later `set_flags`; the plain `H` below a root mounts, and keeps its
/// other flags free.
#[cfg(debug_assertions)]
#[test]
fn a_hotkeys_node_never_takes_keys_or_focus_in_debug() {
    for (with, mount) in [
        (NodeFlags::KEYS, true),
        (NodeFlags::FOCUSABLE, true),
        (NodeFlags::KEYS, false),
        (NodeFlags::FOCUSABLE, false),
    ] {
        let mut t = NodeTable::new();
        let root = t.mount(None, At::End, spec()).unwrap();
        let hspec = |flags| MountSpec {
            flags: NodeFlags::HOTKEYS | flags,
            ..spec()
        };
        let what = format!("{with:?} at {}", if mount { "mount" } else { "set_flags" });
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if mount {
                let _ = t.mount(Some(root), At::End, hspec(with));
            } else {
                let h = t
                    .mount(Some(root), At::End, hspec(NodeFlags::NONE))
                    .unwrap();
                t.set_flags(h, NodeFlags::POINTER).unwrap();
                let _ = t.set_flags(h, with);
            }
        }));
        let message = panicked.expect_err(&what);
        let message = message
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| message.downcast_ref::<String>().map(String::as_str))
            .unwrap_or_default();
        assert!(
            message.contains("a NodeFlags::HOTKEYS node never carries KEYS or FOCUSABLE"),
            "{what}: {message:?}"
        );
    }
}

#[cfg(not(debug_assertions))]
#[test]
fn second_hotkeys_mount_is_refused_and_counted_in_release() {
    let mut t = NodeTable::new();
    let root = t.mount(None, At::End, spec()).unwrap();
    let h1 = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                flags: NodeFlags::HOTKEYS,
                hotkeys_preempt: true,
                ..spec()
            },
        )
        .unwrap();
    let h2 = t
        .mount(
            Some(root),
            At::End,
            MountSpec {
                flags: NodeFlags::HOTKEYS,
                hotkeys_preempt: false,
                ..spec()
            },
        )
        .unwrap();
    assert_eq!(t.hotkey_node(), Some(h1));
    assert!(t.hotkeys_preempt());
    assert_eq!(t.hotkeys_refused(), 1);
    assert!(!t.node(h2).unwrap().flags().contains(NodeFlags::HOTKEYS));
}
