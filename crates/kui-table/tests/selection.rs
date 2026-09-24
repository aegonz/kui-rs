use kui::composites::{AxisRange, CellRange, TableIndex};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use kui_table::{
    CellRegionSet, IntervalSet, RowSelection, SelectionChange, SelectionChangeKind,
    SelectionRevisions, TableSelectionController, TableSubscription,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RowKey(u64);

fn revisions(value: u64) -> SelectionRevisions {
    SelectionRevisions {
        data_ordering: value,
        data_universe: value,
        column_order: value,
        column_schema: value,
    }
}

fn axis(start: u64, end: u64) -> AxisRange {
    AxisRange::from_u64(start, end).unwrap()
}

fn cells(row_start: u64, row_end: u64, column_start: u64, column_end: u64) -> CellRange {
    CellRange::new(axis(row_start, row_end), axis(column_start, column_end))
}

fn record_changes(
    controller: &TableSelectionController<RowKey>,
) -> (Arc<Mutex<Vec<SelectionChange<RowKey>>>>, TableSubscription) {
    let changes = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&changes);
    let subscription = controller
        .subscribe_and_snapshot(Arc::new(move |change| {
            sink.lock().unwrap().push(change);
        }))
        .unwrap()
        .subscription;
    (changes, subscription)
}

#[test]
fn selection_subscription_returns_one_snapshot_and_one_live_subscription() {
    let controller = TableSelectionController::new();
    controller.select_key(RowKey(1));
    let changes = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&changes);

    let binding = controller
        .subscribe_and_snapshot(Arc::new(move |change| {
            sink.lock().unwrap().push(change);
        }))
        .expect("selection subscription snapshot");

    assert!(binding.snapshot.rows.contains_explicit(&RowKey(1)));
    controller.select_key(RowKey(2));
    assert_eq!(changes.lock().unwrap().len(), 1);
    assert!(binding.snapshot.rows.contains_explicit(&RowKey(1)));
    assert!(!binding.snapshot.rows.contains_explicit(&RowKey(2)));
}

#[test]
#[cfg(feature = "test-introspection")]
fn selection_subscription_listener_exhaustion_is_typed_and_leaks_nothing() {
    let controller = TableSelectionController::<RowKey>::new();
    controller.set_listener_sequence_for_test(u64::MAX);

    let result = controller.subscribe_and_snapshot(Arc::new(|_| {}));
    let error = match result {
        Ok(_) => panic!("exhausted listener IDs must not produce a binding"),
        Err(error) => error,
    };

    assert_eq!(error.kind, kui_table::TableErrorKind::InvalidSource);
    assert!(controller.snapshot().rows.is_empty());
}

#[test]
fn million_row_range_uses_one_interval() {
    let mut rows = RowSelection::<RowKey>::default();
    rows.add_range(7, AxisRange::from_u64(0, 1_000_000).unwrap());

    assert_eq!(rows.interval_count(), 1);
    assert_eq!(rows.explicit_key_count(), 0);
    assert!(rows.contains_index(7, TableIndex::new(999_999)));
}

#[test]
fn select_all_uses_all_except_without_enumeration() {
    let mut rows = RowSelection::<RowKey>::default();
    rows.select_all(11);
    rows.exclude_key(RowKey(9));

    assert_eq!(rows.all_except_universe_revision(), Some(11));
    assert_eq!(rows.excluded_key_count(), 1);
    assert!(!rows.contains_key(11, &RowKey(9)));
    assert!(rows.contains_key(11, &RowKey(10)));
}

#[test]
fn rectangles_normalize_without_allocating_selected_cells() {
    let mut cells = CellRegionSet::default();
    cells.add(CellRange::new(
        AxisRange::from_u64(0, 1_000_000).unwrap(),
        AxisRange::from_u64(0, 16_384).unwrap(),
    ));
    cells.add(CellRange::new(
        AxisRange::from_u64(500_000, 1_000_001).unwrap(),
        AxisRange::from_u64(0, 16_384).unwrap(),
    ));

    assert_eq!(cells.region_count(), 1);
    assert!(cells.contains(TableIndex::new(1_000_000), TableIndex::new(8_000)));
}

#[test]
fn structural_revisions_clear_only_revision_scoped_selection() {
    let controller = TableSelectionController::new();
    controller.select_key(RowKey(5));
    controller.set_cell_range(
        SelectionRevisions {
            data_ordering: 1,
            data_universe: 1,
            column_order: 1,
            column_schema: 1,
        },
        CellRange::new(
            AxisRange::from_u64(10, 20).unwrap(),
            AxisRange::from_u64(2, 4).unwrap(),
        ),
    );
    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 2,
        data_universe: 1,
        column_order: 1,
        column_schema: 1,
    });

    let snapshot = controller.snapshot();
    assert!(snapshot.rows.contains_explicit(&RowKey(5)));
    assert!(snapshot.cells.regions().is_empty());
}

#[test]
fn sort_preserves_all_except_but_filter_or_page_clears_it() {
    let controller = TableSelectionController::<RowKey>::new();
    controller.select_all(7);
    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 2,
        data_universe: 7,
        column_order: 1,
        column_schema: 1,
    });

    assert_eq!(
        controller.snapshot().rows.all_except_universe_revision(),
        Some(7)
    );

    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 3,
        data_universe: 8,
        column_order: 1,
        column_schema: 1,
    });

    assert_eq!(
        controller.snapshot().rows.all_except_universe_revision(),
        None
    );
}

#[test]
fn row_change_detail_cap_is_eight_total_across_keys_and_ranges() {
    let detailed = TableSelectionController::new();
    for key in 0..7 {
        detailed.select_key(RowKey(key));
    }
    let (detailed_changes, _subscription) = record_changes(&detailed);
    detailed.set_row_range(3, axis(10, 20));
    let detailed_changes = detailed_changes.lock().unwrap();
    assert_eq!(detailed_changes.len(), 1);
    match &detailed_changes[0].kind {
        SelectionChangeKind::Rows {
            changed_keys,
            changed_ranges,
            all_except_changed,
        } => {
            assert_eq!(changed_keys.len(), 7);
            assert_eq!(changed_ranges.as_ref(), &[axis(10, 20)]);
            assert!(!all_except_changed);
        }
        other => panic!("eight aggregate details must remain precise, got {other:?}"),
    }

    let reset = TableSelectionController::new();
    for key in 0..8 {
        reset.select_key(RowKey(key));
    }
    let (reset_changes, _subscription) = record_changes(&reset);
    reset.set_row_range(3, axis(10, 20));
    assert!(matches!(
        reset_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Reset
    ));
}

#[test]
fn revision_only_reconcile_is_an_exact_no_op_without_scoped_selection() {
    let controller = TableSelectionController::<RowKey>::new();
    controller.select_key(RowKey(4));
    let before = controller.snapshot();
    let (changes, _subscription) = record_changes(&controller);

    controller.reconcile_revisions(revisions(9));

    let after = controller.snapshot();
    assert!(Arc::ptr_eq(&before, &after));
    assert!(after.rows.contains_explicit(&RowKey(4)));
    assert!(changes.lock().unwrap().is_empty());
}

#[test]
fn clear_emits_the_narrowest_bounded_change_for_one_category() {
    let rows = TableSelectionController::new();
    rows.select_key(RowKey(1));
    let (row_changes, _subscription) = record_changes(&rows);
    rows.clear();
    assert!(matches!(
        &row_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Rows {
            changed_keys,
            changed_ranges,
            all_except_changed: false,
        } if changed_keys.as_ref() == [RowKey(1)] && changed_ranges.is_empty()
    ));

    let cell_controller = TableSelectionController::<RowKey>::new();
    cell_controller.set_cell_range(revisions(1), cells(1, 3, 2, 5));
    let (cell_changes, _subscription) = record_changes(&cell_controller);
    cell_controller.clear();
    assert!(matches!(
        &cell_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Cells { changed_regions }
            if changed_regions.as_ref() == [cells(1, 3, 2, 5)]
    ));

    let active = TableSelectionController::<RowKey>::new();
    active.set_active(revisions(1), TableIndex::new(7), TableIndex::new(8));
    let (active_changes, _subscription) = record_changes(&active);
    active.clear();
    assert!(matches!(
        active_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::ActiveCell {
            old: Some((row, column)),
            new: None,
        } if row == TableIndex::new(7) && column == TableIndex::new(8)
    ));

    let mixed = TableSelectionController::new();
    mixed.select_key(RowKey(1));
    mixed.set_cell_range(revisions(1), cells(0, 1, 0, 1));
    let (mixed_changes, _subscription) = record_changes(&mixed);
    mixed.clear();
    assert!(matches!(
        mixed_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Reset
    ));
}

#[test]
fn one_rectangle_change_detail_is_inline_owned_and_outlives_the_controller() {
    let controller = TableSelectionController::<RowKey>::new();
    let (changes, subscription) = record_changes(&controller);
    let selected_range = cells(1, 3, 2, 5);

    controller.set_cell_range(revisions(1), selected_range);
    drop(subscription);
    drop(controller);

    let changes = changes.lock().unwrap();
    let SelectionChangeKind::Cells { changed_regions } = &changes[0].kind else {
        panic!("one rectangular edit must retain bounded cell detail");
    };
    assert_eq!(changed_regions.as_slice(), &[selected_range]);
    assert!(
        !changed_regions.spilled(),
        "the common one-rectangle notification must remain in owned inline storage",
    );
}

#[test]
fn empty_cell_set_clears_while_empty_add_and_toggle_are_exact_no_ops() {
    let controller = TableSelectionController::<RowKey>::new();
    controller.set_cell_range(revisions(1), cells(4, 8, 2, 6));
    let empty = CellRange::new(axis(4, 4), axis(2, 6));
    let (changes, _subscription) = record_changes(&controller);

    controller.set_cell_range(revisions(1), empty);
    assert!(controller.snapshot().cells.regions().is_empty());
    assert!(matches!(
        &changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Cells { changed_regions }
            if changed_regions.as_ref() == [cells(4, 8, 2, 6)]
    ));

    changes.lock().unwrap().clear();
    let before_add = controller.snapshot();
    controller.add_cell_range(revisions(99), empty);
    assert!(Arc::ptr_eq(&before_add, &controller.snapshot()));
    let before_toggle = controller.snapshot();
    controller.toggle_cell_range(revisions(99), empty);
    assert!(Arc::ptr_eq(&before_toggle, &controller.snapshot()));
    assert!(changes.lock().unwrap().is_empty());
}

#[derive(Clone, Copy)]
struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn endpoint(&mut self) -> usize {
        (self.next() % 65) as usize
    }
}

fn ordered_endpoints(random: &mut XorShift64) -> (usize, usize) {
    let first = random.endpoint();
    let second = random.endpoint();
    (first.min(second), first.max(second))
}

fn assert_intervals_match(set: &IntervalSet, expected: &[bool; 64]) {
    let mut actual = [false; 64];
    let mut previous_end = None;
    for range in set.intervals() {
        assert!(!range.is_empty());
        if let Some(end) = previous_end {
            assert!(end < range.start(), "adjacent intervals must coalesce");
        }
        previous_end = Some(range.end_exclusive());
        for index in range.start().get()..range.end_exclusive().get() {
            actual[index as usize] = true;
        }
    }
    assert_eq!(&actual, expected);
    for (index, expected) in expected.iter().copied().enumerate() {
        assert_eq!(set.contains(TableIndex::new(index as u64)), expected);
    }
}

#[test]
fn interval_set_matches_dense_oracle_for_ten_thousand_operations() {
    let mut random = XorShift64(0x6a09_e667_f3bc_c909);
    let mut set = IntervalSet::default();
    let mut expected = [false; 64];

    for _ in 0..10_000 {
        let operation = random.next() % 3;
        let (start, end) = ordered_endpoints(&mut random);
        let range = axis(start as u64, end as u64);
        match operation {
            0 => {
                set.add(range);
                expected[start..end].fill(true);
            }
            1 => {
                set.remove(range);
                expected[start..end].fill(false);
            }
            _ => {
                set.toggle(range);
                for selected in &mut expected[start..end] {
                    *selected = !*selected;
                }
            }
        }
        assert_intervals_match(&set, &expected);
    }
}

fn assert_regions_match(set: &CellRegionSet, expected: &[bool; 64 * 64]) {
    let mut actual = [false; 64 * 64];
    let regions = set.regions();
    for (index, region) in regions.iter().enumerate() {
        assert!(!region.rows.is_empty());
        assert!(!region.columns.is_empty());
        if index != 0 {
            let previous = regions[index - 1];
            assert!(
                (
                    previous.rows.start(),
                    previous.rows.end_exclusive(),
                    previous.columns.start(),
                    previous.columns.end_exclusive(),
                ) < (
                    region.rows.start(),
                    region.rows.end_exclusive(),
                    region.columns.start(),
                    region.columns.end_exclusive(),
                ),
                "regions must remain lexicographically sorted"
            );
        }
        for other in &regions[..index] {
            assert!(region.intersection(*other).is_none());
            assert!(
                !(region.rows == other.rows
                    && (region.columns.end_exclusive() == other.columns.start()
                        || other.columns.end_exclusive() == region.columns.start())),
                "horizontally adjacent compatible regions must coalesce"
            );
            assert!(
                !(region.columns == other.columns
                    && (region.rows.end_exclusive() == other.rows.start()
                        || other.rows.end_exclusive() == region.rows.start())),
                "vertically adjacent compatible regions must coalesce"
            );
        }
        for row in region.rows.start().get()..region.rows.end_exclusive().get() {
            for column in region.columns.start().get()..region.columns.end_exclusive().get() {
                actual[row as usize * 64 + column as usize] = true;
            }
        }
    }
    assert_eq!(&actual, expected);
    for row in 0..64 {
        for column in 0..64 {
            assert_eq!(
                set.contains(TableIndex::new(row), TableIndex::new(column)),
                expected[row as usize * 64 + column as usize]
            );
        }
    }
}

#[test]
fn cell_region_set_matches_dense_oracle_for_ten_thousand_operations() {
    let mut random = XorShift64(0xbb67_ae85_84ca_a73b);
    let mut set = CellRegionSet::default();
    let mut expected = [false; 64 * 64];

    for _ in 0..10_000 {
        let operation = random.next() % 3;
        let (row_start, row_end) = ordered_endpoints(&mut random);
        let (column_start, column_end) = ordered_endpoints(&mut random);
        let range = cells(
            row_start as u64,
            row_end as u64,
            column_start as u64,
            column_end as u64,
        );
        match operation {
            0 => set.add(range),
            1 => set.remove(range),
            _ => set.toggle(range),
        }
        for row in row_start..row_end {
            for column in column_start..column_end {
                let selected = &mut expected[row * 64 + column];
                match operation {
                    0 => *selected = true,
                    1 => *selected = false,
                    _ => *selected = !*selected,
                }
            }
        }
        assert_regions_match(&set, &expected);
    }
}

#[test]
fn empty_and_u64_boundary_geometry_never_wraps_or_creates_regions() {
    let mut intervals = IntervalSet::default();
    intervals.add(axis(u64::MAX - 2, u64::MAX));
    intervals.add(axis(u64::MAX, u64::MAX));
    assert_eq!(intervals.len(), 1);
    assert!(intervals.contains(TableIndex::new(u64::MAX - 1)));
    assert!(!intervals.contains(TableIndex::new(u64::MAX)));
    intervals.toggle(axis(u64::MAX - 1, u64::MAX));
    assert!(intervals.contains(TableIndex::new(u64::MAX - 2)));
    assert!(!intervals.contains(TableIndex::new(u64::MAX - 1)));

    let mut regions = CellRegionSet::default();
    regions.add(cells(u64::MAX - 2, u64::MAX, u64::MAX - 3, u64::MAX));
    regions.add(CellRange::new(
        axis(u64::MAX, u64::MAX),
        axis(u64::MAX - 1, u64::MAX),
    ));
    regions.toggle(CellRange::new(
        axis(u64::MAX - 2, u64::MAX),
        axis(u64::MAX, u64::MAX),
    ));
    assert_eq!(regions.region_count(), 1);
    assert!(regions.contains(TableIndex::new(u64::MAX - 1), TableIndex::new(u64::MAX - 1)));
}

#[test]
fn empty_row_range_operations_have_no_revision_side_effects() {
    let mut rows = RowSelection::<RowKey>::default();
    rows.add_range(4, axis(10, 20));
    rows.remove_range(99, axis(15, 15));
    rows.toggle_range(99, axis(15, 15));
    rows.add_range(99, axis(15, 15));

    assert_eq!(rows.interval_count(), 1);
    assert!(rows.contains_index(4, TableIndex::new(15)));
}

#[test]
fn multi_overlap_coalescence_reaches_a_fixed_point() {
    let mut regions = CellRegionSet::default();
    regions.add(cells(0, 1, 0, 2));
    regions.add(cells(1, 3, 0, 1));
    regions.add(cells(1, 3, 1, 2));
    regions.add(cells(0, 3, 2, 4));
    regions.add(cells(0, 3, 1, 3));

    assert_eq!(regions.regions(), &[cells(0, 3, 0, 4)]);
}

#[test]
fn row_selection_transitions_preserve_mode_and_revision_invariants() {
    let mut rows = RowSelection::default();
    rows.select_key(RowKey(1));
    rows.add_range(4, axis(10, 20));
    assert!(rows.contains_explicit(&RowKey(1)));
    assert!(rows.contains_index(4, TableIndex::new(15)));

    rows.select_all(7);
    assert_eq!(rows.explicit_key_count(), 0);
    assert_eq!(rows.interval_count(), 0);
    rows.toggle_key(RowKey(9));
    assert!(!rows.contains_key(7, &RowKey(9)));
    rows.select_key(RowKey(9));
    assert!(rows.contains_key(7, &RowKey(9)));
    rows.exclude_key(RowKey(10));
    rows.exclude_key(RowKey(10));
    assert_eq!(rows.excluded_key_count(), 1);

    rows.add_range(8, axis(30, 40));
    assert_eq!(rows.all_except_universe_revision(), None);
    assert!(rows.contains_index(8, TableIndex::new(35)));
    rows.select_all(11);
    rows.toggle_range(9, axis(2, 3));
    assert_eq!(rows.all_except_universe_revision(), None);
    assert!(rows.contains_index(9, TableIndex::new(2)));

    let controller = TableSelectionController::<RowKey>::new();
    controller.select_key(RowKey(5));
    controller.set_row_range(4, axis(100, 200));
    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 5,
        data_universe: 0,
        column_order: 0,
        column_schema: 0,
    });
    assert_eq!(controller.snapshot().rows.interval_count(), 0);

    controller.select_all(12);
    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 99,
        data_universe: 12,
        column_order: 99,
        column_schema: 99,
    });
    assert_eq!(
        controller.snapshot().rows.all_except_universe_revision(),
        Some(12)
    );
    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 100,
        data_universe: 13,
        column_order: 100,
        column_schema: 100,
    });
    assert_eq!(
        controller.snapshot().rows.all_except_universe_revision(),
        None
    );
}

#[test]
fn row_revisions_clear_only_ordered_ranges_and_preserve_stable_keys() {
    let controller = TableSelectionController::new();
    controller.set_row_range(4, axis(10, 20));
    controller.select_key(RowKey(5));

    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 4,
        data_universe: 91,
        column_order: 0,
        column_schema: 0,
    });
    let universe_only = controller.snapshot();
    assert!(universe_only.rows.contains_index(4, TableIndex::new(12)));
    assert!(universe_only.rows.contains_explicit(&RowKey(5)));

    controller.reconcile_revisions(SelectionRevisions {
        data_ordering: 5,
        data_universe: 92,
        column_order: 0,
        column_schema: 0,
    });
    let reordered = controller.snapshot();
    assert_eq!(reordered.rows.interval_count(), 0);
    assert!(reordered.rows.contains_explicit(&RowKey(5)));
}

#[test]
fn every_cell_coordinate_revision_independently_invalidates_regions_and_active() {
    let initial = SelectionRevisions {
        data_ordering: 1,
        data_universe: 2,
        column_order: 3,
        column_schema: 4,
    };
    let changed = [
        SelectionRevisions {
            data_ordering: 9,
            ..initial
        },
        SelectionRevisions {
            data_universe: 9,
            ..initial
        },
        SelectionRevisions {
            column_order: 9,
            ..initial
        },
        SelectionRevisions {
            column_schema: 9,
            ..initial
        },
    ];

    for changed_revisions in changed {
        let controller = TableSelectionController::new();
        controller.select_key(RowKey(77));
        controller.set_cell_range(initial, cells(4, 8, 3, 6));
        controller.set_active(initial, TableIndex::new(5), TableIndex::new(4));
        controller.reconcile_revisions(changed_revisions);
        let snapshot = controller.snapshot();
        assert!(snapshot.rows.contains_explicit(&RowKey(77)));
        assert!(snapshot.cells.regions().is_empty());
        assert_eq!(snapshot.cells.active, None);
        assert_eq!(snapshot.cells.anchor, None);
        assert_eq!(snapshot.cells.revisions, changed_revisions);
    }
}

#[test]
fn partial_rectangle_toggle_is_true_symmetric_difference() {
    let mut regions = CellRegionSet::default();
    regions.add(cells(0, 4, 0, 4));
    regions.toggle(cells(2, 6, 2, 6));

    assert!(regions.contains(TableIndex::new(0), TableIndex::new(0)));
    assert!(!regions.contains(TableIndex::new(3), TableIndex::new(3)));
    assert!(regions.contains(TableIndex::new(5), TableIndex::new(5)));
    assert!(!regions.contains(TableIndex::new(1), TableIndex::new(5)));
    assert!(!regions.contains(TableIndex::new(5), TableIndex::new(1)));
}

fn add_disjoint_cell_regions(controller: &TableSelectionController<RowKey>, count: u64) {
    for index in 0..count {
        let start = index * 2;
        controller.add_cell_range(revisions(1), cells(start, start + 1, 0, 1));
    }
}

#[test]
fn cell_change_detail_cap_is_exactly_eight_then_reset_at_nine() {
    let detailed = TableSelectionController::new();
    add_disjoint_cell_regions(&detailed, 7);
    let (detailed_changes, _subscription) = record_changes(&detailed);
    detailed.set_cell_range(revisions(1), cells(100, 101, 0, 1));
    assert!(matches!(
        &detailed_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Cells { changed_regions }
            if changed_regions.len() == 8
    ));

    let reset = TableSelectionController::new();
    add_disjoint_cell_regions(&reset, 8);
    let (reset_changes, _subscription) = record_changes(&reset);
    reset.set_cell_range(revisions(1), cells(100, 101, 0, 1));
    assert!(matches!(
        reset_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Reset
    ));

    let clear_detailed = TableSelectionController::new();
    add_disjoint_cell_regions(&clear_detailed, 8);
    let (clear_detailed_changes, _subscription) = record_changes(&clear_detailed);
    clear_detailed.clear();
    assert!(matches!(
        &clear_detailed_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Cells { changed_regions }
            if changed_regions.len() == 8
    ));

    let clear_reset = TableSelectionController::new();
    add_disjoint_cell_regions(&clear_reset, 9);
    let (clear_reset_changes, _subscription) = record_changes(&clear_reset);
    clear_reset.clear();
    assert!(matches!(
        clear_reset_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Reset
    ));
}

#[test]
fn published_snapshots_are_immutable_and_match_each_commit() {
    let controller = TableSelectionController::new();
    let initial = controller.snapshot();
    let (changes, _subscription) = record_changes(&controller);

    controller.select_key(RowKey(1));
    let selected = controller.snapshot();
    controller.toggle_key(RowKey(1));
    let cleared = controller.snapshot();

    assert!(!initial.rows.contains_explicit(&RowKey(1)));
    assert!(selected.rows.contains_explicit(&RowKey(1)));
    assert!(!cleared.rows.contains_explicit(&RowKey(1)));
    assert!(!Arc::ptr_eq(&initial, &selected));
    assert!(!Arc::ptr_eq(&selected, &cleared));
    let changes = changes.lock().unwrap();
    assert_eq!(changes.len(), 2);
    assert!(Arc::ptr_eq(&changes[0].snapshot, &selected));
    assert!(Arc::ptr_eq(&changes[1].snapshot, &cleared));
    assert_eq!(changes[0].sequence, 1);
    assert_eq!(changes[1].sequence, 2);
}

#[test]
fn concurrent_commits_lose_no_updates_and_publish_in_sequence_order() {
    const WORKERS: usize = 32;
    let controller = Arc::new(TableSelectionController::new());
    let sequences = Arc::new(Mutex::new(Vec::new()));
    let sequence_sink = Arc::clone(&sequences);
    let _subscription = controller
        .subscribe_and_snapshot(Arc::new(move |change| {
            sequence_sink.lock().unwrap().push(change.sequence);
        }))
        .unwrap()
        .subscription;
    let start = Arc::new(Barrier::new(WORKERS + 1));
    let workers = (0..WORKERS)
        .map(|index| {
            let controller = Arc::clone(&controller);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                controller.select_key(RowKey(index as u64));
            })
        })
        .collect::<Vec<_>>();
    start.wait();
    for worker in workers {
        worker.join().unwrap();
    }

    let snapshot = controller.snapshot();
    assert_eq!(snapshot.rows.explicit_key_count(), WORKERS);
    for index in 0..WORKERS {
        assert!(snapshot.rows.contains_explicit(&RowKey(index as u64)));
    }
    assert_eq!(
        sequences.lock().unwrap().as_slice(),
        &(1..=WORKERS as u64).collect::<Vec<_>>()
    );
}

#[test]
fn reentrant_publication_is_fifo_and_captures_listeners_at_commit() {
    let controller = Arc::new(TableSelectionController::new());
    let self_seen = Arc::new(Mutex::new(Vec::new()));
    let observer_seen = Arc::new(Mutex::new(Vec::new()));
    let self_subscription = Arc::new(Mutex::new(None::<TableSubscription>));

    let callback_controller = Arc::clone(&controller);
    let callback_seen = Arc::clone(&self_seen);
    let callback_subscription = Arc::clone(&self_subscription);
    let subscription = controller
        .subscribe_and_snapshot(Arc::new(move |change| {
            callback_seen.lock().unwrap().push(change.sequence);
            if change.sequence == 1 {
                drop(callback_subscription.lock().unwrap().take());
                callback_controller.select_key(RowKey(2));
            }
        }))
        .unwrap()
        .subscription;
    *self_subscription.lock().unwrap() = Some(subscription);

    let observer_sink = Arc::clone(&observer_seen);
    let _observer = controller
        .subscribe_and_snapshot(Arc::new(move |change| {
            observer_sink.lock().unwrap().push(change.sequence);
        }))
        .unwrap()
        .subscription;

    controller.select_key(RowKey(1));

    assert_eq!(self_seen.lock().unwrap().as_slice(), &[1]);
    assert_eq!(observer_seen.lock().unwrap().as_slice(), &[1, 2]);
    let snapshot = controller.snapshot();
    assert!(snapshot.rows.contains_explicit(&RowKey(1)));
    assert!(snapshot.rows.contains_explicit(&RowKey(2)));
}

#[test]
fn dropped_subscription_receives_no_later_selection_changes() {
    let controller = TableSelectionController::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let call_sink = Arc::clone(&calls);
    let subscription = controller
        .subscribe_and_snapshot(Arc::new(move |_| {
            call_sink.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap()
        .subscription;
    controller.select_key(RowKey(1));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    drop(subscription);
    controller.select_key(RowKey(2));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
#[cfg(feature = "test-introspection")]
fn checked_sequence_exhaustion_preserves_exact_snapshot_and_emits_nothing() {
    let controller = TableSelectionController::new();
    controller.set_sequence_for_test(u64::MAX - 1);
    let (changes, _subscription) = record_changes(&controller);

    controller.select_key(RowKey(1));
    let at_max = controller.snapshot();
    assert_eq!(changes.lock().unwrap()[0].sequence, u64::MAX);
    controller.select_key(RowKey(2));
    let after_rejected = controller.snapshot();

    assert!(Arc::ptr_eq(&at_max, &after_rejected));
    assert!(after_rejected.rows.contains_explicit(&RowKey(1)));
    assert!(!after_rejected.rows.contains_explicit(&RowKey(2)));
    assert_eq!(changes.lock().unwrap().len(), 1);
}

#[test]
fn revision_invalidation_uses_narrow_events_and_does_not_promote_anchor() {
    let region_controller = TableSelectionController::new();
    region_controller.set_cell_range(revisions(1), cells(2, 4, 3, 5));
    let (region_changes, _subscription) = record_changes(&region_controller);
    region_controller.reconcile_revisions(revisions(2));
    assert!(matches!(
        &region_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Cells { changed_regions }
            if changed_regions.as_ref() == [cells(2, 4, 3, 5)]
    ));

    let active_controller = TableSelectionController::<RowKey>::new();
    active_controller.set_active(revisions(1), TableIndex::new(2), TableIndex::new(3));
    assert_eq!(active_controller.snapshot().cells.anchor, None);
    let (active_changes, _subscription) = record_changes(&active_controller);
    active_controller.reconcile_revisions(revisions(2));
    assert!(matches!(
        active_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::ActiveCell {
            old: Some((row, column)),
            new: None,
        } if row == TableIndex::new(2) && column == TableIndex::new(3)
    ));

    let mixed = TableSelectionController::new();
    mixed.set_cell_range(revisions(1), cells(0, 1, 0, 1));
    mixed.set_active(revisions(1), TableIndex::ZERO, TableIndex::ZERO);
    let (mixed_changes, _subscription) = record_changes(&mixed);
    mixed.add_cell_range(revisions(2), cells(4, 5, 4, 5));
    assert!(matches!(
        mixed_changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Reset
    ));
    let mixed_snapshot = mixed.snapshot();
    assert!(mixed_snapshot.cells.active.is_none());
    assert!(mixed_snapshot.cells.anchor.is_none());
    assert_eq!(mixed_snapshot.cells.regions(), &[cells(4, 5, 4, 5)]);
}

#[test]
fn clearing_all_except_reports_the_mode_transition_without_enumeration() {
    let controller = TableSelectionController::<RowKey>::new();
    controller.select_all(5);
    let (changes, _subscription) = record_changes(&controller);
    controller.clear();
    assert!(matches!(
        &changes.lock().unwrap()[0].kind,
        SelectionChangeKind::Rows {
            changed_keys,
            changed_ranges,
            all_except_changed: true,
        } if changed_keys.is_empty() && changed_ranges.is_empty()
    ));
}
