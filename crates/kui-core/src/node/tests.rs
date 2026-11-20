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
    assert_eq!((t.len(), t.slots(), t.row_slots()), (1, 1, 0));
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
    assert_eq!(indices, [0, 1, 2, 3]);
    let mut freed = NodeRows::EMPTY;
    t.unmount(a, |u| freed = u.rows).unwrap();
    assert_eq!(freed, a_rows, "the owner learns which rows to clear");
    assert_eq!(t.live_rows(), 1);
    let c = t.mount(Some(root), At::End, with(3)).unwrap();
    let c_rows = t.node(c).unwrap().rows();
    for (old, new) in a_rows.iter().zip(c_rows.iter()) {
        assert_eq!(old.index(), new.index());
        assert!(new.generation() > old.generation());
    }
    assert_eq!((t.live_rows(), t.row_slots()), (4, 4));
    // A new count replaces the block; the old one is free for reuse.
    let old = t.set_rows(c, 2).unwrap();
    assert_eq!(old, c_rows);
    assert_eq!(t.node(c).unwrap().rows().len(), 2);
    assert_eq!((t.live_rows(), t.row_slots()), (3, 6));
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
    assert_eq!((totals.runs, totals.glyphs), (2, 40));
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
    let qty = t.mount(Some(row), At::End, field).unwrap();
    let price = t.mount(Some(row), At::End, field).unwrap();
    let route: Vec<_> = t
        .ancestors(qty)
        .filter(|&id| t.node(id).unwrap().flags().contains(NodeFlags::KEYS))
        .collect();
    assert_eq!(route, [qty, form]);
    let focus_order: Vec<_> = t
        .preorder(form)
        .unwrap()
        .filter(|&id| t.node(id).unwrap().flags().contains(NodeFlags::FOCUSABLE))
        .collect();
    assert_eq!(focus_order, [qty, price]);
    assert_eq!(t.set_flags(price, NodeFlags::KEYS), Ok(field.flags));
    let focusable = |t: &NodeTable| {
        t.preorder(form)
            .unwrap()
            .filter(|&id| t.node(id).unwrap().flags().contains(NodeFlags::FOCUSABLE))
            .count()
    };
    assert_eq!(focusable(&t), 1);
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
    assert_eq!(t.node(next).unwrap().rows().get(0).unwrap().index(), 2);
    assert_eq!(t.id_at(0), None);
}
