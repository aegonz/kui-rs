mod cell;
mod row;

pub use cell::{CellRegionSet, CellSelection, SelectionRevisions};
pub use row::{IntervalSet, RowSelection};

use std::sync::Arc;

use arc_swap::ArcSwap;
use kui::composites::{AxisRange, CellRange, TableIndex};
use parking_lot::Mutex;
use smallvec::SmallVec;

use crate::{ChangeBroadcaster, TableDataError, TableKey, TableSourceBinding};

const MAX_DETAILED_CHANGES: usize = 8;
type CellCoordinate = (TableIndex, TableIndex);
type ActiveChange = (Option<CellCoordinate>, Option<CellCoordinate>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableSelection<RowKey: TableKey> {
    pub rows: RowSelection<RowKey>,
    pub cells: CellSelection,
}

impl<RowKey: TableKey> Default for TableSelection<RowKey> {
    fn default() -> Self {
        Self {
            rows: RowSelection::default(),
            cells: CellSelection::default(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectionChangeKind<RowKey: TableKey> {
    Rows {
        changed_keys: Arc<[RowKey]>,
        changed_ranges: Arc<[AxisRange]>,
        all_except_changed: bool,
    },
    Cells {
        changed_regions: SmallVec<[CellRange; 4]>,
    },
    ActiveCell {
        old: Option<(TableIndex, TableIndex)>,
        new: Option<(TableIndex, TableIndex)>,
    },
    Reset,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionChange<RowKey: TableKey> {
    pub sequence: u64,
    pub snapshot: Arc<TableSelection<RowKey>>,
    pub kind: SelectionChangeKind<RowKey>,
}

#[derive(Default)]
struct MutationState {
    sequence: u64,
}

#[cfg(test)]
type BindingSnapshotHook = Arc<dyn Fn() + Send + Sync>;

/// Atomically publishes immutable compact selection snapshots.
pub struct TableSelectionController<RowKey: TableKey> {
    snapshot: ArcSwap<TableSelection<RowKey>>,
    mutation: Mutex<MutationState>,
    changes: ChangeBroadcaster<SelectionChange<RowKey>>,
    #[cfg(test)]
    after_binding_snapshot: Mutex<Option<BindingSnapshotHook>>,
}

pub type TableSelectionBinding<RowKey> = TableSourceBinding<TableSelection<RowKey>>;

impl<RowKey: TableKey> Default for TableSelectionController<RowKey> {
    fn default() -> Self {
        Self::new()
    }
}

impl<RowKey: TableKey> TableSelectionController<RowKey> {
    pub fn new() -> Self {
        Self {
            snapshot: ArcSwap::from_pointee(TableSelection::default()),
            mutation: Mutex::new(MutationState::default()),
            changes: ChangeBroadcaster::default(),
            #[cfg(test)]
            after_binding_snapshot: Mutex::new(None),
        }
    }

    pub fn snapshot(&self) -> Arc<TableSelection<RowKey>> {
        self.snapshot.load_full()
    }

    fn binding_snapshot(&self) -> Arc<TableSelection<RowKey>> {
        let snapshot = self.snapshot.load_full();
        #[cfg(test)]
        {
            let hook = self.after_binding_snapshot.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        snapshot
    }

    /// Capture one immutable selection snapshot and install its live listener
    /// in the same publication handshake. A racing commit is represented by
    /// the snapshot, a delivered change, or both, but can never be absent from
    /// both sides of the binding.
    pub fn subscribe_and_snapshot(
        &self,
        listener: Arc<dyn Fn(SelectionChange<RowKey>) + Send + Sync>,
    ) -> Result<TableSelectionBinding<RowKey>, TableDataError> {
        self.changes
            .subscribe_and_snapshot(listener, || self.binding_snapshot())
    }

    pub fn select_key(&self, key: RowKey) {
        self.commit(move |current, next| {
            next.rows.select_key(key.clone());
            (next != current).then(|| row_change(vec![key], Vec::new(), false))
        });
    }

    pub fn toggle_key(&self, key: RowKey) {
        self.commit(move |current, next| {
            next.rows.toggle_key(key.clone());
            (next != current).then(|| row_change(vec![key], Vec::new(), false))
        });
    }

    pub fn select_all(&self, universe_revision: u64) {
        self.commit(move |current, next| {
            let changed_keys: Vec<_> = current.rows.explicit_keys().cloned().collect();
            let changed_ranges = current.rows.intervals().to_vec();
            next.rows.select_all(universe_revision);
            (next != current).then(|| row_change(changed_keys, changed_ranges, true))
        });
    }

    pub fn set_row_range(&self, ordering_revision: u64, range: AxisRange) {
        self.commit(move |current, next| {
            let changed_keys: Vec<_> = current.rows.explicit_keys().cloned().collect();
            let mut changed_ranges = current.rows.intervals().to_vec();
            if !range.is_empty() {
                changed_ranges.push(range);
            }
            let all_except_changed = current.rows.all_except_universe_revision().is_some();
            next.rows.clear();
            next.rows.add_range(ordering_revision, range);
            (next != current).then(|| row_change(changed_keys, changed_ranges, all_except_changed))
        });
    }

    pub fn set_cell_range(&self, revisions: SelectionRevisions, range: CellRange) {
        self.mutate_cells(revisions, range, CellMutation::Set);
    }

    pub fn add_cell_range(&self, revisions: SelectionRevisions, range: CellRange) {
        self.mutate_cells(revisions, range, CellMutation::Add);
    }

    pub fn toggle_cell_range(&self, revisions: SelectionRevisions, range: CellRange) {
        self.mutate_cells(revisions, range, CellMutation::Toggle);
    }

    /// Replaces the complete interaction-owned cell state in one publication.
    ///
    /// Drag callers build `cells` from their press-time compact baseline. This
    /// prevents intermediate pointer positions from accumulating mutations and
    /// keeps active, anchor, regions, and their coordinate revisions atomic.
    pub(crate) fn replace_interaction_cells(&self, cells: CellSelection) {
        self.commit(move |current, next| {
            if current.cells == cells {
                return None;
            }
            next.cells = cells;
            Some(SelectionChangeKind::Reset)
        });
    }

    /// Replaces both compact row and cell interaction state atomically.
    pub(crate) fn replace_interaction_selection(
        &self,
        rows: RowSelection<RowKey>,
        cells: CellSelection,
    ) {
        self.commit(move |current, next| {
            if current.rows == rows && current.cells == cells {
                return None;
            }
            next.rows = rows;
            next.cells = cells;
            Some(SelectionChangeKind::Reset)
        });
    }

    /// Selects the complete logical row and cell universes in constant shape.
    ///
    /// A non-empty row universe is represented by one `AllExcept` mode and a
    /// non-empty cell universe by one rectangle. Logical rows or cells are
    /// never visited. The active coordinate is retained only when both axes
    /// contain it, and becomes the anchor for subsequent range extension.
    pub(crate) fn select_all_rows_and_cells(
        &self,
        revisions: SelectionRevisions,
        row_count: TableIndex,
        column_count: TableIndex,
        active: Option<CellCoordinate>,
    ) {
        let mut rows = RowSelection::default();
        if row_count != TableIndex::ZERO {
            rows.select_all(revisions.data_universe);
        }

        let full_rows = AxisRange::new(TableIndex::ZERO, row_count)
            .expect("zero is before every logical row count");
        let full_columns = AxisRange::new(TableIndex::ZERO, column_count)
            .expect("zero is before every logical column count");
        let full_cells = (!full_rows.is_empty() && !full_columns.is_empty()).then(|| {
            let mut regions = CellRegionSet::default();
            regions.add(CellRange::new(full_rows, full_columns));
            regions
        });

        let active = active.filter(|(row, column)| *row < row_count && *column < column_count);
        self.commit(move |current, next| {
            next.rows = rows;
            if let Some(regions) = full_cells {
                next.cells = CellSelection {
                    active,
                    anchor: active,
                    regions,
                    revisions,
                };
            } else {
                next.cells.regions.clear();
                next.cells.active = None;
                next.cells.anchor = None;
            }
            (next != current).then_some(SelectionChangeKind::Reset)
        });
    }

    pub fn set_active(&self, revisions: SelectionRevisions, row: TableIndex, column: TableIndex) {
        self.commit(move |current, next| {
            let old_active = current.cells.active;
            let structural_change = current.cells.revisions != revisions;
            let discarded_regions = structural_change && !current.cells.regions.is_empty();
            let discarded_anchor = structural_change && current.cells.anchor.is_some();
            if structural_change {
                next.cells.regions.clear();
                next.cells.active = None;
                next.cells.anchor = None;
            }
            next.cells.revisions = revisions;
            next.cells.active = Some((row, column));
            if next == current {
                None
            } else if discarded_regions || discarded_anchor {
                Some(SelectionChangeKind::Reset)
            } else {
                Some(SelectionChangeKind::ActiveCell {
                    old: old_active,
                    new: next.cells.active,
                })
            }
        });
    }

    pub fn reconcile_revisions(&self, revisions: SelectionRevisions) {
        self.commit(move |current, next| {
            let old_rows = current.rows.clone();
            next.rows
                .reconcile(revisions.data_ordering, revisions.data_universe);
            let row_changed = next.rows != old_rows;
            let changed_ranges = if row_changed {
                old_rows.intervals().to_vec()
            } else {
                Vec::new()
            };
            let all_except_changed =
                old_rows.all_except_universe_revision() != next.rows.all_except_universe_revision();

            let has_scoped_cells = !current.cells.regions.is_empty()
                || current.cells.active.is_some()
                || current.cells.anchor.is_some();
            let cell_revision_changed = has_scoped_cells && current.cells.revisions != revisions;
            let changed_regions = if cell_revision_changed {
                current
                    .cells
                    .regions
                    .regions()
                    .iter()
                    .copied()
                    .collect::<SmallVec<_>>()
            } else {
                SmallVec::new()
            };
            let active_changed = cell_revision_changed && current.cells.active.is_some();
            let anchor_changed = cell_revision_changed && current.cells.anchor.is_some();
            if cell_revision_changed {
                next.cells.regions.clear();
                next.cells.active = None;
                next.cells.anchor = None;
                next.cells.revisions = revisions;
            }

            selection_change_for_categories(
                row_changed.then_some((Vec::new(), changed_ranges, all_except_changed)),
                (!changed_regions.is_empty()).then_some(changed_regions),
                active_changed.then_some((current.cells.active, None)),
                anchor_changed,
            )
        });
    }

    pub fn clear(&self) {
        self.commit(|current, next| {
            if current.rows.is_empty()
                && current.cells.regions.is_empty()
                && current.cells.active.is_none()
                && current.cells.anchor.is_none()
            {
                return None;
            }
            let row_change = (!current.rows.is_empty()).then(|| {
                (
                    current.rows.explicit_keys().cloned().collect(),
                    current.rows.intervals().to_vec(),
                    current.rows.all_except_universe_revision().is_some(),
                )
            });
            let cell_change = (!current.cells.regions.is_empty())
                .then(|| current.cells.regions.regions().iter().copied().collect());
            let active_change = current.cells.active.map(|active| (Some(active), None));
            let anchor_changed = current.cells.anchor.is_some();

            next.rows.clear();
            next.cells.regions.clear();
            next.cells.active = None;
            next.cells.anchor = None;
            selection_change_for_categories(row_change, cell_change, active_change, anchor_changed)
        });
    }

    #[cfg(feature = "test-introspection")]
    pub fn set_sequence_for_test(&self, sequence: u64) {
        self.mutation.lock().sequence = sequence;
    }

    #[cfg(any(test, feature = "test-introspection"))]
    pub fn set_listener_sequence_for_test(&self, sequence: u64) {
        self.changes.set_next_listener_id_for_test(sequence);
    }

    #[cfg(test)]
    pub(crate) fn set_after_binding_snapshot_hook_for_test(&self, hook: BindingSnapshotHook) {
        *self.after_binding_snapshot.lock() = Some(hook);
    }

    fn mutate_cells(
        &self,
        revisions: SelectionRevisions,
        range: CellRange,
        operation: CellMutation,
    ) {
        let empty = range.rows.is_empty() || range.columns.is_empty();
        if empty && !matches!(operation, CellMutation::Set) {
            return;
        }
        self.commit(move |current, next| {
            let structural_change = current.cells.revisions != revisions;
            let had_scoped_cells = !current.cells.regions.is_empty()
                || current.cells.active.is_some()
                || current.cells.anchor.is_some();
            let discard_scoped_cells = structural_change && had_scoped_cells;
            let discarded_active = discard_scoped_cells && current.cells.active.is_some();
            let discarded_anchor = discard_scoped_cells && current.cells.anchor.is_some();
            let mut changed_regions = if structural_change {
                current.cells.regions.regions().iter().copied().collect()
            } else {
                SmallVec::new()
            };
            if discard_scoped_cells {
                next.cells.regions.clear();
                next.cells.active = None;
                next.cells.anchor = None;
            }
            match operation {
                CellMutation::Set => {
                    if !structural_change {
                        changed_regions.extend_from_slice(current.cells.regions.regions());
                    }
                    next.cells.regions.clear();
                    if !empty {
                        next.cells.regions.add(range);
                        changed_regions.push(range);
                    }
                }
                CellMutation::Add => {
                    next.cells.regions.add(range);
                    changed_regions.push(range);
                }
                CellMutation::Toggle => {
                    next.cells.regions.toggle(range);
                    changed_regions.push(range);
                }
            }
            if !next.cells.regions.is_empty()
                || next.cells.active.is_some()
                || next.cells.anchor.is_some()
                || discard_scoped_cells
            {
                next.cells.revisions = revisions;
            }

            if next == current {
                None
            } else {
                selection_change_for_categories(
                    None,
                    (!changed_regions.is_empty()).then_some(changed_regions),
                    discarded_active.then_some((current.cells.active, None)),
                    discarded_anchor,
                )
            }
        });
    }

    fn commit(
        &self,
        update: impl FnOnce(
            &TableSelection<RowKey>,
            &mut TableSelection<RowKey>,
        ) -> Option<SelectionChangeKind<RowKey>>,
    ) {
        let mut mutation = self.mutation.lock();
        let current = self.snapshot.load_full();
        let mut next = (*current).clone();
        let Some(kind) = update(&current, &mut next) else {
            return;
        };
        let Some(sequence) = mutation.sequence.checked_add(1) else {
            return;
        };
        let snapshot = Arc::new(next);
        self.snapshot.store(Arc::clone(&snapshot));
        mutation.sequence = sequence;
        self.changes.publish_after_unlock(
            SelectionChange {
                sequence,
                snapshot,
                kind,
            },
            mutation,
        );
    }
}

#[derive(Clone, Copy)]
enum CellMutation {
    Set,
    Add,
    Toggle,
}

fn row_change<RowKey: TableKey>(
    changed_keys: Vec<RowKey>,
    changed_ranges: Vec<AxisRange>,
    all_except_changed: bool,
) -> SelectionChangeKind<RowKey> {
    if changed_keys.len().saturating_add(changed_ranges.len()) > MAX_DETAILED_CHANGES {
        SelectionChangeKind::Reset
    } else {
        SelectionChangeKind::Rows {
            changed_keys: changed_keys.into(),
            changed_ranges: changed_ranges.into(),
            all_except_changed,
        }
    }
}

fn selection_change_for_categories<RowKey: TableKey>(
    rows: Option<(Vec<RowKey>, Vec<AxisRange>, bool)>,
    cells: Option<SmallVec<[CellRange; 4]>>,
    active: Option<ActiveChange>,
    anchor_changed: bool,
) -> Option<SelectionChangeKind<RowKey>> {
    let category_count = usize::from(rows.is_some())
        + usize::from(cells.is_some())
        + usize::from(active.is_some())
        + usize::from(anchor_changed);
    match (category_count, rows, cells, active, anchor_changed) {
        (0, _, _, _, _) => None,
        (1, Some((keys, ranges, all_except_changed)), None, None, false) => {
            Some(row_change(keys, ranges, all_except_changed))
        }
        (1, None, Some(regions), None, false) => Some(cell_change(regions)),
        (1, None, None, Some((old, new)), false) => {
            Some(SelectionChangeKind::ActiveCell { old, new })
        }
        _ => Some(SelectionChangeKind::Reset),
    }
}

fn cell_change<RowKey: TableKey>(
    changed_regions: SmallVec<[CellRange; 4]>,
) -> SelectionChangeKind<RowKey> {
    if changed_regions.len() > MAX_DETAILED_CHANGES {
        SelectionChangeKind::Reset
    } else {
        SelectionChangeKind::Cells { changed_regions }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::sync::{Condvar, OnceLock, Weak};
    use std::time::Duration;

    use super::*;

    type RecordedChanges = Arc<Mutex<Vec<SelectionChange<u64>>>>;

    struct ReentrantSelectionKey {
        id: u64,
        source: Arc<OnceLock<Weak<TableSelectionController<ReentrantSelectionKey>>>>,
        armed: Arc<AtomicBool>,
        acquired: mpsc::Sender<()>,
    }

    impl fmt::Debug for ReentrantSelectionKey {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("ReentrantSelectionKey")
                .field("id", &self.id)
                .finish_non_exhaustive()
        }
    }

    impl Clone for ReentrantSelectionKey {
        fn clone(&self) -> Self {
            Self {
                id: self.id,
                source: Arc::clone(&self.source),
                armed: Arc::clone(&self.armed),
                acquired: self.acquired.clone(),
            }
        }
    }

    impl PartialEq for ReentrantSelectionKey {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }

    impl Eq for ReentrantSelectionKey {}

    impl Hash for ReentrantSelectionKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }

    impl Drop for ReentrantSelectionKey {
        fn drop(&mut self) {
            if !self.armed.swap(false, Ordering::AcqRel) {
                return;
            }
            if let Some(source) = self.source.get().and_then(Weak::upgrade) {
                drop(source.mutation.lock());
            }
            let _ = self.acquired.send(());
        }
    }

    fn revisions(value: u64) -> SelectionRevisions {
        SelectionRevisions {
            data_ordering: value,
            data_universe: value,
            column_order: value,
            column_schema: value,
        }
    }

    fn cells(row_start: u64, row_end: u64, column_start: u64, column_end: u64) -> CellRange {
        CellRange::new(
            AxisRange::from_u64(row_start, row_end).unwrap(),
            AxisRange::from_u64(column_start, column_end).unwrap(),
        )
    }

    fn record_changes(
        controller: &TableSelectionController<u64>,
    ) -> (RecordedChanges, TableSelectionBinding<u64>) {
        let changes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&changes);
        let binding = controller
            .subscribe_and_snapshot(Arc::new(move |change| {
                sink.lock().unwrap().push(change);
            }))
            .expect("selection binding");
        (changes, binding)
    }

    fn toggled_drag_from_baseline(
        baseline: &CellSelection,
        revisions: SelectionRevisions,
        anchor: CellCoordinate,
        active: CellCoordinate,
        rectangle: CellRange,
    ) -> CellSelection {
        let mut next = baseline.clone();
        next.regions.toggle(rectangle);
        next.active = Some(active);
        next.anchor = Some(anchor);
        next.revisions = revisions;
        next
    }

    #[test]
    fn overflow_retires_row_keys_after_releasing_selection_mutation() {
        const TIMEOUT: Duration = Duration::from_secs(5);

        let source_slot = Arc::new(OnceLock::new());
        let armed = Arc::new(AtomicBool::new(false));
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let controller = Arc::new(TableSelectionController::<ReentrantSelectionKey>::new());
        source_slot
            .set(Arc::downgrade(&controller))
            .unwrap_or_else(|_| panic!("selection source slot must initialize exactly once"));
        let key = |id| ReentrantSelectionKey {
            id,
            source: Arc::clone(&source_slot),
            armed: Arc::clone(&armed),
            acquired: acquired_tx.clone(),
        };

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let callback_gate = Arc::clone(&gate);
        let (entered_tx, entered_rx) = mpsc::channel();
        let binding = controller
            .subscribe_and_snapshot(Arc::new(move |_| {
                entered_tx.send(()).unwrap();
                let (released, wake) = &*callback_gate;
                let released = released.lock().unwrap();
                drop(wake.wait_while(released, |released| !*released).unwrap());
            }))
            .unwrap();
        let first_controller = Arc::clone(&controller);
        let first_key = key(1);
        let first = std::thread::spawn(move || first_controller.select_key(first_key));
        entered_rx
            .recv_timeout(TIMEOUT)
            .expect("first selection callback must block the publication drain");

        for id in 2..=64 {
            controller.select_key(key(id));
        }
        armed.store(true, Ordering::Release);
        let overflow_controller = Arc::clone(&controller);
        let overflow_key = key(65);
        let overflow = std::thread::spawn(move || overflow_controller.select_key(overflow_key));

        acquired_rx.recv_timeout(TIMEOUT).expect(
            "discarded row-key Drop must acquire selection mutation after commit releases it",
        );
        overflow.join().unwrap();
        {
            let (released, wake) = &*gate;
            *released.lock().unwrap() = true;
            wake.notify_all();
        }
        first.join().unwrap();
        drop(binding);
    }

    #[test]
    fn drag_move_publishes_active_anchor_and_rectangle_atomically() {
        let controller = TableSelectionController::<u64>::new();
        controller.select_key(91);
        let (changes, _subscription) = record_changes(&controller);
        let revisions = revisions(7);
        let anchor = (TableIndex::new(2), TableIndex::new(3));
        let active = (TableIndex::new(8), TableIndex::new(7));
        let rectangle = cells(2, 9, 3, 8);
        let mut regions = CellRegionSet::default();
        regions.add(rectangle);

        controller.replace_interaction_cells(CellSelection {
            active: Some(active),
            anchor: Some(anchor),
            regions,
            revisions,
        });

        let changes = changes.lock().unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].sequence, 2);
        assert_eq!(changes[0].snapshot.cells.active, Some(active));
        assert_eq!(changes[0].snapshot.cells.anchor, Some(anchor));
        assert_eq!(changes[0].snapshot.cells.regions(), &[rectangle]);
        assert_eq!(changes[0].snapshot.cells.revisions, revisions);
        assert!(changes[0].snapshot.rows.contains_explicit(&91));
    }

    #[test]
    fn toggle_drag_reapplies_press_baseline_instead_of_accumulating_intermediate_regions() {
        let controller = TableSelectionController::<u64>::new();
        controller.add_cell_range(revisions(3), cells(0, 2, 0, 2));
        controller.add_cell_range(revisions(3), cells(10, 12, 10, 12));
        let baseline = controller.snapshot().cells.clone();
        let (changes, _subscription) = record_changes(&controller);
        let anchor = (TableIndex::new(1), TableIndex::new(1));

        let moves = [
            (cells(1, 9, 1, 9), (TableIndex::new(8), TableIndex::new(8))),
            (cells(1, 4, 1, 4), (TableIndex::new(3), TableIndex::new(3))),
            (cells(1, 6, 1, 6), (TableIndex::new(5), TableIndex::new(5))),
        ];
        for (rectangle, active) in moves {
            controller.replace_interaction_cells(toggled_drag_from_baseline(
                &baseline,
                revisions(3),
                anchor,
                active,
                rectangle,
            ));
        }

        let expected = toggled_drag_from_baseline(
            &baseline,
            revisions(3),
            anchor,
            (TableIndex::new(5), TableIndex::new(5)),
            cells(1, 6, 1, 6),
        );
        let mut accumulated = baseline.clone();
        for (rectangle, active) in moves {
            accumulated.regions.toggle(rectangle);
            accumulated.active = Some(active);
            accumulated.anchor = Some(anchor);
            accumulated.revisions = revisions(3);
        }

        assert_eq!(controller.snapshot().cells, expected);
        assert_ne!(controller.snapshot().cells, accumulated);
        let changes = changes.lock().unwrap();
        assert_eq!(changes.len(), moves.len());
        assert!(changes.iter().all(|change| {
            change.snapshot.cells.active.is_some()
                && change.snapshot.cells.anchor == Some(anchor)
                && !change.snapshot.cells.regions.is_empty()
        }));
    }

    #[test]
    fn full_interaction_replacement_commits_rows_and_cells_once_and_exactly() {
        let controller = TableSelectionController::<u64>::new();
        controller.select_key(1);
        let (changes, _subscription) = record_changes(&controller);

        let mut rows = RowSelection::default();
        rows.select_all(41);
        rows.exclude_key(9);
        let mut regions = CellRegionSet::default();
        regions.add(cells(4, 10, 6, 12));
        let cells = CellSelection {
            active: Some((TableIndex::new(9), TableIndex::new(11))),
            anchor: Some((TableIndex::new(4), TableIndex::new(6))),
            regions,
            revisions: revisions(41),
        };

        controller.replace_interaction_selection(rows.clone(), cells.clone());

        let snapshot = controller.snapshot();
        assert_eq!(snapshot.rows, rows);
        assert_eq!(snapshot.cells, cells);
        assert!(!snapshot.rows.contains_explicit(&1));
        assert_eq!(changes.lock().unwrap().len(), 1);

        let before_no_op = controller.snapshot();
        controller.replace_interaction_selection(rows, cells);
        assert!(Arc::ptr_eq(&before_no_op, &controller.snapshot()));
        assert_eq!(changes.lock().unwrap().len(), 1);
    }

    #[test]
    fn primary_select_all_has_constant_shape_and_one_publication() {
        let controller = TableSelectionController::<u64>::new();
        let (changes, _subscription) = record_changes(&controller);
        let revisions = revisions(53);
        let active = (TableIndex::new(17), TableIndex::new(11));

        controller.select_all_rows_and_cells(
            revisions,
            TableIndex::new(1_000_000),
            TableIndex::new(100_000),
            Some(active),
        );

        let snapshot = controller.snapshot();
        assert_eq!(snapshot.rows.all_except_universe_revision(), Some(53));
        assert_eq!(snapshot.rows.explicit_key_count(), 0);
        assert_eq!(snapshot.rows.interval_count(), 0);
        assert_eq!(snapshot.rows.excluded_key_count(), 0);
        assert_eq!(snapshot.cells.regions.region_count(), 1);
        assert_eq!(snapshot.cells.regions(), &[cells(0, 1_000_000, 0, 100_000)]);
        assert_eq!(snapshot.cells.active, Some(active));
        assert_eq!(snapshot.cells.anchor, Some(active));
        assert_eq!(snapshot.cells.revisions, revisions);
        assert_eq!(changes.lock().unwrap().len(), 1);

        let before_no_op = controller.snapshot();
        controller.select_all_rows_and_cells(
            revisions,
            TableIndex::new(1_000_000),
            TableIndex::new(100_000),
            Some(active),
        );
        assert!(Arc::ptr_eq(&before_no_op, &controller.snapshot()));
        assert_eq!(changes.lock().unwrap().len(), 1);
    }

    #[test]
    fn zero_row_select_all_is_an_empty_no_op_and_clears_existing_selection() {
        let controller = TableSelectionController::<u64>::new();
        let initial = controller.snapshot();
        let (changes, _subscription) = record_changes(&controller);

        controller.select_all_rows_and_cells(
            revisions(61),
            TableIndex::ZERO,
            TableIndex::new(1_000_000),
            Some((TableIndex::ZERO, TableIndex::ZERO)),
        );

        let snapshot = controller.snapshot();
        assert!(snapshot.rows.is_empty());
        assert!(snapshot.cells.regions.is_empty());
        assert_eq!(snapshot.cells.active, None);
        assert_eq!(snapshot.cells.anchor, None);
        assert!(Arc::ptr_eq(&initial, &snapshot));
        assert!(changes.lock().unwrap().is_empty());

        controller.select_key(7);
        controller.set_cell_range(revisions(3), cells(2, 4, 5, 8));
        changes.lock().unwrap().clear();
        controller.select_all_rows_and_cells(
            revisions(62),
            TableIndex::ZERO,
            TableIndex::new(1_000_000),
            Some((TableIndex::ZERO, TableIndex::ZERO)),
        );

        let cleared = controller.snapshot();
        assert!(cleared.rows.is_empty());
        assert!(cleared.cells.regions.is_empty());
        assert_eq!(cleared.cells.active, None);
        assert_eq!(cleared.cells.anchor, None);
        assert_eq!(changes.lock().unwrap().len(), 1);
    }

    #[test]
    fn exact_no_op_replacements_preserve_snapshot_identity_and_publish_nothing() {
        let controller = TableSelectionController::<u64>::new();
        let initial = controller.snapshot();
        let (changes, _subscription) = record_changes(&controller);

        controller.replace_interaction_cells(CellSelection::default());
        controller.replace_interaction_selection(RowSelection::default(), CellSelection::default());

        assert!(Arc::ptr_eq(&initial, &controller.snapshot()));
        assert!(changes.lock().unwrap().is_empty());
    }
    #[test]
    fn subscribe_and_snapshot_covers_a_commit_stored_after_snapshot_capture() {
        let controller = Arc::new(TableSelectionController::<u64>::new());
        let writer = Arc::new(Mutex::new(None));
        let writer_slot = Arc::clone(&writer);
        let hook_controller = Arc::clone(&controller);
        controller.set_after_binding_snapshot_hook_for_test(Arc::new(move || {
            let writer_controller = Arc::clone(&hook_controller);
            let handle = std::thread::spawn(move || writer_controller.select_key(9));
            *writer_slot.lock().expect("writer slot poisoned") = Some(handle);
            while !hook_controller.snapshot().rows.contains_explicit(&9) {
                std::thread::yield_now();
            }
        }));

        let changes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&changes);
        let binding = controller
            .subscribe_and_snapshot(Arc::new(move |change| {
                sink.lock()
                    .expect("selection changes poisoned")
                    .push(change);
            }))
            .expect("selection binding");
        writer
            .lock()
            .expect("writer slot poisoned")
            .take()
            .expect("snapshot hook starts one writer")
            .join()
            .expect("selection writer completes");

        let in_snapshot = binding.snapshot.rows.contains_explicit(&9);
        let in_change = changes
            .lock()
            .expect("selection changes poisoned")
            .iter()
            .any(|change| change.snapshot.rows.contains_explicit(&9));
        assert!(
            in_snapshot || in_change,
            "a commit stored after snapshot capture must be returned or delivered"
        );
    }
}
