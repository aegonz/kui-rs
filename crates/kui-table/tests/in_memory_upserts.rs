#![cfg(feature = "test-introspection")]

//! Keyed upserts, removes and transactions on the in-memory source. Every
//! source here starts with a paused worker, and `drain_worker_inline` runs
//! its jobs on the test thread, so each publish reaches the listener before
//! the drain returns.

use std::sync::{Arc, LazyLock, Mutex};

use kui::RuntimeContext;
use kui::composites::AxisRange;
use kui_table::{
    DataChangeKind, DataChangeSet, InMemoryTableDataSource, IntentReceipt, IntentState,
    IntentToken, SortDirection, SortRequest, TableChangeSet, TableDataSnapshot, TableDataSource,
    TableIndex, TableLoadState, TableSubscription,
};

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("upsert runtime must build")
});

type Source = InMemoryTableDataSource<u64, u64, u8>;

/// The one sortable column: a row's value.
const VALUE: u8 = 0;

#[derive(Clone, Copy)]
enum Shape {
    /// No query: display order is storage order.
    Plain,
    /// Sorted ascending by value.
    Sorted,
    /// Values below the bound pass the filter.
    FilteredBelow(u64),
}

/// A paused source of `count` rows (key `k` holds `k * 10`) under `shape`,
/// with a listener that records every data change after the setup.
struct Fixture {
    source: Source,
    changes: Arc<Mutex<Vec<DataChangeSet<u8>>>>,
    _subscription: TableSubscription,
}

impl Fixture {
    fn new(count: u64, shape: Shape) -> Self {
        Self::with_rows((0..count).map(|key| (key, key * 10)).collect(), shape)
    }

    fn with_rows(rows: Vec<(u64, u64)>, shape: Shape) -> Self {
        let runtime = RuntimeContext::new(RUNTIME.handle().clone());
        let source = Source::new_with_paused_worker(runtime, rows).unwrap();
        source
            .register_comparator(VALUE, Arc::new(|left: &u64, right: &u64| left.cmp(right)))
            .unwrap();
        let setup = match shape {
            Shape::Plain => None,
            Shape::Sorted => Some(source.request_sort(SortRequest::single(
                VALUE,
                SortDirection::Ascending,
                token(),
            ))),
            Shape::FilteredBelow(bound) => Some(
                source
                    .controls()
                    .request_filter(token(), Some(Arc::new(move |value: &u64| *value < bound))),
            ),
        };
        source.drain_worker_inline();
        if let Some(receipt) = setup {
            assert_eq!(state(&receipt), IntentState::Committed);
        }
        let changes = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&changes);
        let subscription = source
            .subscribe_and_snapshot(Arc::new(move |change| {
                if let TableChangeSet::Data(change) = change {
                    recorded.lock().unwrap().push(change);
                }
            }))
            .unwrap()
            .subscription;
        Self {
            source,
            changes,
            _subscription: subscription,
        }
    }

    /// Run every admitted job on this thread; return what it published.
    fn drain(&self) -> Vec<DataChangeSet<u8>> {
        self.source.drain_worker_inline();
        std::mem::take(&mut *self.changes.lock().unwrap())
    }

    fn key_at(&self, row: u64) -> u64 {
        match self.source.snapshot().row_key(TableIndex::new(row)) {
            TableLoadState::Ready(key) => key,
            other => panic!("row {row} is not ready: {other:?}"),
        }
    }

    fn value_of(&self, key: u64) -> Option<u64> {
        self.source.snapshot().row_for_key(&key).copied()
    }

    fn row_count(&self) -> u64 {
        self.source.snapshot().row_count().get()
    }
}

fn token() -> IntentToken {
    IntentToken::fresh().expect("the token counter is not exhausted")
}

/// A receipt's state without waiting: the inline drain has settled it.
fn state(receipt: &IntentReceipt) -> IntentState {
    receipt
        .completion()
        .expect("the source accepted this intent")
        .state()
}

fn range(start: u64, end: u64) -> AxisRange {
    AxisRange::new(TableIndex::new(start), TableIndex::new(end)).unwrap()
}

fn rows_kind(ranges: &[AxisRange]) -> DataChangeKind<u8> {
    DataChangeKind::Rows(ranges.iter().copied().collect())
}

#[test]
fn value_only_upsert_publishes_one_row_range_and_keeps_ordering() {
    let fixture = Fixture::new(1_000, Shape::Sorted);
    let before = fixture.source.snapshot().revisions();
    // 5,001 sorts between 5,000 (key 500) and 5,010 (key 501): no row moves.
    let receipt = fixture.source.upsert(token(), [(500, 5_001)]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, rows_kind(&[range(500, 501)]));
    let after = fixture.source.snapshot().revisions();
    assert_eq!(after.content, before.content + 1);
    assert_eq!(after.ordering, before.ordering);
    assert_eq!(after.universe, before.universe);
    assert_eq!(fixture.value_of(500), Some(5_001));
    assert_eq!(fixture.key_at(500), 500);
}

#[test]
fn upsert_that_moves_a_row_bumps_ordering() {
    let fixture = Fixture::new(1_000, Shape::Sorted);
    let before = fixture.source.snapshot().revisions();
    let receipt = fixture.source.upsert(token(), [(10, 99_999)]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, DataChangeKind::Ordering);
    let after = fixture.source.snapshot().revisions();
    assert_eq!(after.ordering, before.ordering + 1);
    assert_eq!(after.universe, before.universe);
    assert_eq!(fixture.key_at(999), 10);
    assert_eq!(fixture.key_at(10), 11);
}

#[test]
fn upsert_of_a_new_key_inserts_at_its_sorted_position() {
    let fixture = Fixture::new(1_000, Shape::Sorted);
    // 55 sorts between 50 (key 5) and 60 (key 6).
    let receipt = fixture.source.upsert(token(), [(5_000, 55)]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, DataChangeKind::Universe);
    assert_eq!(fixture.row_count(), 1_001);
    assert_eq!(fixture.key_at(6), 5_000);
    assert_eq!(fixture.key_at(7), 6);
}

#[test]
fn upsert_that_leaves_the_filter_removes_the_row_from_display() {
    // Keys 0..500 hold values below 5,000.
    let fixture = Fixture::new(1_000, Shape::FilteredBelow(5_000));
    assert_eq!(fixture.row_count(), 500);
    let receipt = fixture.source.upsert(token(), [(3, 6_000)]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, DataChangeKind::Universe);
    assert_eq!(fixture.row_count(), 499);
    assert_eq!(fixture.key_at(3), 4);
    // The row stays in the store, outside the filter.
    assert_eq!(fixture.value_of(3), Some(6_000));
}

#[test]
fn remove_drops_the_row_and_its_key() {
    let fixture = Fixture::new(10, Shape::Plain);
    let receipt = fixture.source.remove(token(), [4]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, DataChangeKind::Universe);
    assert_eq!(fixture.value_of(4), None);
    assert_eq!(fixture.row_count(), 9);
    assert_eq!(fixture.key_at(4), 5);

    // Unsorted display order is storage order: the next new key takes the
    // freed slot, between keys 3 and 5.
    let reinsert = fixture.source.upsert(token(), [(100, 7)]);
    fixture.drain();
    assert_eq!(state(&reinsert), IntentState::Committed);
    assert_eq!(fixture.row_count(), 10);
    assert_eq!(fixture.key_at(4), 100);
    assert_eq!(fixture.key_at(5), 5);
}

#[test]
fn transaction_applies_upserts_and_removes_as_one_publish() {
    let fixture = Fixture::new(10, Shape::Plain);
    let sequence = fixture.source.snapshot().revisions();
    let mut transaction = fixture.source.transaction(token());
    transaction.upsert(2, 21).remove(5).upsert(20, 200);
    let receipt = transaction.commit();
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1, "one transaction, one publish");
    assert_eq!(changes[0].kind, DataChangeKind::Universe);
    assert_eq!(
        fixture.source.snapshot().revisions().content,
        sequence.content + 1
    );
    assert_eq!(fixture.value_of(2), Some(21));
    assert_eq!(fixture.value_of(5), None);
    assert_eq!(fixture.value_of(20), Some(200));
    assert_eq!(fixture.row_count(), 10);
    // Upserts apply before removes: key 20 takes a new slot, not key 5's.
    assert_eq!(fixture.key_at(9), 20);
}

#[test]
fn upsert_batches_admitted_while_paused_coalesce_into_one_publish() {
    let fixture = Fixture::new(10, Shape::Plain);
    let receipts = [
        fixture.source.upsert(token(), [(1, 11)]),
        fixture.source.upsert(token(), [(2, 22)]),
        fixture.source.upsert(token(), [(1, 111)]),
    ];
    assert_eq!(fixture.source.pending_intent_count(), 3);
    let changes = fixture.drain();

    assert_eq!(changes.len(), 1, "one job, one publish");
    assert_eq!(changes[0].kind, rows_kind(&[range(1, 3)]));
    for receipt in &receipts {
        assert_eq!(state(receipt), IntentState::Committed);
    }
    assert_eq!(fixture.value_of(1), Some(111));
    assert_eq!(fixture.value_of(2), Some(22));
    assert_eq!(fixture.source.pending_intent_count(), 0);
}

#[test]
fn twenty_scattered_upserts_publish_at_most_twenty_ranges() {
    let fixture = Fixture::new(100_000, Shape::Plain);
    let keys: Vec<u64> = (0..20).map(|step| step * 5_000 + 7).collect();
    let receipt = fixture
        .source
        .upsert(token(), keys.iter().map(|&key| (key, key * 10 + 1)));
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    let expected: Vec<AxisRange> = keys.iter().map(|&key| range(key, key + 1)).collect();
    match &changes[0].kind {
        DataChangeKind::Rows(ranges) => assert_eq!(ranges.as_slice(), expected.as_slice()),
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[test]
fn an_old_snapshot_reads_its_rows_after_an_upsert() {
    let fixture = Fixture::new(10, Shape::Plain);
    let old = fixture.source.snapshot();
    let receipt = fixture.source.upsert(token(), [(3, 31)]);
    fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(old.row_for_key(&3), Some(&30));
    assert_eq!(fixture.value_of(3), Some(31));
}

#[test]
fn a_replace_supersedes_upserts_admitted_before_it() {
    let fixture = Fixture::new(10, Shape::Plain);
    let upsert = fixture.source.upsert(token(), [(1, 11)]);
    let remove = fixture.source.remove(token(), [2]);
    let replace_token = token();
    let replace = fixture
        .source
        .replace(replace_token, (0..5).map(|key| (key, key * 100)).collect());

    for receipt in [&upsert, &remove] {
        assert_eq!(
            state(receipt),
            IntentState::Superseded { by: replace_token }
        );
    }
    assert_eq!(fixture.source.pending_intent_count(), 1);
    let changes = fixture.drain();
    assert_eq!(state(&replace), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(fixture.value_of(1), Some(100));
    assert_eq!(fixture.value_of(2), Some(200));
    assert_eq!(fixture.row_count(), 5);
}

#[test]
fn upserts_admitted_after_a_replace_apply_on_top_of_it() {
    let fixture = Fixture::new(10, Shape::Plain);
    let replace = fixture
        .source
        .replace(token(), (0..5).map(|key| (key, key * 100)).collect());
    let upsert = fixture.source.upsert(token(), [(2, 7)]);
    let remove = fixture.source.remove(token(), [4]);
    let changes = fixture.drain();

    for receipt in [&replace, &upsert, &remove] {
        assert_eq!(state(receipt), IntentState::Committed);
    }
    assert_eq!(changes.len(), 1, "the replace and its edits publish once");
    assert_eq!(fixture.value_of(2), Some(7));
    assert_eq!(fixture.value_of(4), None);
    assert_eq!(fixture.row_count(), 4);
}

#[test]
fn an_upsert_of_equal_values_publishes_nothing() {
    let fixture = Fixture::new(10, Shape::Sorted);
    let before = fixture.source.snapshot();
    let receipt = fixture.source.upsert(token(), [(3, 30), (4, 40)]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert!(changes.is_empty());
    assert!(Arc::ptr_eq(&before, &fixture.source.snapshot()));
}

#[test]
fn an_empty_batch_commits_at_admission() {
    let fixture = Fixture::new(10, Shape::Plain);
    let receipt = fixture.source.upsert(token(), []);
    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(fixture.source.pending_intent_count(), 0);
    let empty = fixture.source.transaction(token()).commit();
    assert_eq!(state(&empty), IntentState::Committed);
}

#[test]
fn an_update_outside_the_filter_publishes_no_rows() {
    let fixture = Fixture::new(10, Shape::FilteredBelow(50));
    let before = fixture.source.snapshot().revisions();
    // Key 8 (80) is filtered out before and after.
    let receipt = fixture.source.upsert(token(), [(8, 81)]);
    let changes = fixture.drain();

    assert_eq!(state(&receipt), IntentState::Committed);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].kind, rows_kind(&[]));
    let after = fixture.source.snapshot().revisions();
    assert_eq!(after.content, before.content + 1);
    assert_eq!(after.ordering, before.ordering);
}

#[test]
fn ties_keep_storage_order_after_a_patch() {
    // Three tie groups: values 0, 1, 2.
    let fixture = Fixture::with_rows((0..30).map(|key| (key, key % 3)).collect(), Shape::Sorted);
    let remove = fixture.source.remove(token(), [4]);
    fixture.drain();
    let mut transaction = fixture.source.transaction(token());
    transaction.upsert(9, 1).upsert(17, 0).upsert(100, 1);
    let patch = transaction.commit();
    fixture.drain();
    assert_eq!(state(&remove), IntentState::Committed);
    assert_eq!(state(&patch), IntentState::Committed);
    let patched: Vec<u64> = (0..fixture.row_count())
        .map(|row| fixture.key_at(row))
        .collect();

    // Recompute the display from scratch over the same store: sort the
    // other way, then back.
    for direction in [SortDirection::Descending, SortDirection::Ascending] {
        let sort = fixture
            .source
            .request_sort(SortRequest::single(VALUE, direction, token()));
        fixture.drain();
        assert_eq!(state(&sort), IntentState::Committed);
    }
    let recomputed: Vec<u64> = (0..fixture.row_count())
        .map(|row| fixture.key_at(row))
        .collect();
    assert_eq!(patched, recomputed);
    // Key 100 took key 4's freed slot, so it sorts among value 1 by that slot.
    let at = patched.iter().position(|&key| key == 100).unwrap();
    assert_eq!(patched[at - 1], 1);
    assert_eq!(patched[at + 1], 7);
}
