#![cfg(feature = "test-introspection")]

use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use kui::RuntimeContext;
use kui_table::*;

static TEST_RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("in-memory source runtime must build")
});

fn sync_runtime() -> RuntimeContext {
    RuntimeContext::new(TEST_RUNTIME.handle().clone())
}

fn async_runtime() -> RuntimeContext {
    RuntimeContext::new(tokio::runtime::Handle::current())
}

fn measurement_batch<ColumnKey: TableKey>(
    revisions: ColumnRevisions,
    measurements: impl Into<Arc<[ColumnMeasurement<ColumnKey>]>>,
) -> ColumnMeasurementBatch<ColumnKey> {
    ColumnMeasurementBatch::new(
        ColumnMeasurementOrigin::from_revisions(revisions),
        measurements,
    )
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RowKey(u64);

static ROW_KEY_EQ_CALLS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Debug)]
struct CountingRowKey(u64);

impl PartialEq for CountingRowKey {
    fn eq(&self, other: &Self) -> bool {
        ROW_KEY_EQ_CALLS.fetch_add(1, Ordering::Relaxed);
        self.0 == other.0
    }
}

impl Eq for CountingRowKey {}

impl std::hash::Hash for CountingRowKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.0, state);
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Col {
    A,
    B,
    C,
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    symbol: Arc<str>,
}

impl fmt::Display for Row {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.symbol)
    }
}

fn row(symbol: &str) -> Row {
    Row {
        symbol: Arc::from(symbol),
    }
}

fn two_row_source_on(runtime: RuntimeContext) -> InMemoryTableDataSource<Row, RowKey, Col> {
    InMemoryTableDataSource::new(runtime, vec![(RowKey(1), row("A")), (RowKey(2), row("B"))])
        .unwrap()
}

fn two_row_source() -> InMemoryTableDataSource<Row, RowKey, Col> {
    two_row_source_on(sync_runtime())
}

/// Wait for an accepted intent's terminal state.
async fn settled(receipt: &IntentReceipt) -> IntentState {
    receipt
        .completion()
        .expect("the source accepted this intent")
        .settled()
        .await
}

/// A token for a row intent. Row intents carry no uniqueness check, so the
/// process-wide counter serves every test.
fn row_token() -> IntentToken {
    IntentToken::fresh().expect("the token counter is not exhausted")
}

/// Block this thread (never a runtime thread or a listener) until
/// `receipt` settles, for at most five seconds.
fn settle_blocking(receipt: &IntentReceipt) -> IntentState {
    TEST_RUNTIME
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), settled(receipt)).await })
        .expect("the intent settles within five seconds")
}

/// Replace the rows of a source on the shared runtime and wait for the
/// commit.
fn replace_and_wait(source: &InMemoryTableDataSource<Row, RowKey, Col>, rows: Vec<(RowKey, Row)>) {
    assert_eq!(
        settle_blocking(&source.replace(row_token(), rows)),
        IntentState::Committed
    );
}

/// Poll `done` for up to two seconds. A source settles a completion before
/// its listeners run, so a test that reads what a listener saw waits here.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !done() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `eventually` for async tests: it sleeps on the runtime instead of
/// blocking one of its threads.
async fn eventually_async(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[test]
fn row_for_key_lookup_work_is_count_invariant_at_one_million_rows() {
    let rows = (0_u64..1_000_000)
        .map(|value| (CountingRowKey(value), value))
        .collect::<Vec<_>>();
    let source = InMemoryTableDataSource::<u64, CountingRowKey>::new(sync_runtime(), rows).unwrap();
    let snapshot = source.snapshot();

    ROW_KEY_EQ_CALLS.store(0, Ordering::Relaxed);
    assert_eq!(
        snapshot.row_for_key(&CountingRowKey(999_999)),
        Some(&999_999),
    );
    assert!(
        ROW_KEY_EQ_CALLS.load(Ordering::Relaxed) <= 8,
        "stable-key lookup may not scan the logical row array",
    );
}

#[test]
fn row_for_key_follows_replacement_reorder_and_removal() {
    let source = two_row_source();
    let first = source.snapshot();
    assert_eq!(first.row_for_key(&RowKey(1)).unwrap().symbol.as_ref(), "A");

    replace_and_wait(
        &source,
        vec![(RowKey(2), row("B2")), (RowKey(1), row("A2"))],
    );
    let reordered = source.snapshot();
    assert_eq!(
        reordered.row_for_key(&RowKey(1)).unwrap().symbol.as_ref(),
        "A2",
    );

    replace_and_wait(&source, vec![(RowKey(2), row("B3"))]);
    assert!(source.snapshot().row_for_key(&RowKey(1)).is_none());
}

#[test]
fn replace_with_duplicate_keys_rejects_its_completion() {
    let source = two_row_source();
    let before = source.snapshot();
    let receipt = source.replace(
        row_token(),
        vec![(RowKey(1), row("A")), (RowKey(1), row("duplicate"))],
    );
    assert!(receipt.is_accepted(), "admission does not read the rows");
    assert!(matches!(
        settle_blocking(&receipt),
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
    let after = source.snapshot();
    assert!(Arc::ptr_eq(&before, &after));
    assert_eq!(after.row_for_key(&RowKey(2)).unwrap().symbol.as_ref(), "B");
}

fn descriptors(labels: [&str; 3]) -> Vec<TableColumnDescriptor<Row, Col>> {
    [
        (Col::A, labels[0], 100.0),
        (Col::B, labels[1], 120.0),
        (Col::C, labels[2], 140.0),
    ]
    .into_iter()
    .map(|(key, label, width)| {
        TableColumnDescriptor::text(
            key,
            label,
            ColumnWidth::fixed(width).unwrap(),
            ColumnCapabilities {
                sortable: true,
                resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
                reorderable: true,
                row_header: false,
            },
        )
    })
    .collect()
}

fn three_column_source() -> InMemoryTableColumnSource<Row, Col> {
    InMemoryTableColumnSource::new(sync_runtime(), descriptors(["A", "B", "C"])).unwrap()
}

fn restyled_three_descriptors() -> Vec<TableColumnDescriptor<Row, Col>> {
    descriptors(["A restyled", "B restyled", "C restyled"])
}

#[test]
fn data_subscribe_and_snapshot_accounts_for_racing_publish() {
    const ITERATIONS: usize = 256;
    for _ in 0..ITERATIONS {
        let source = Arc::new(two_row_source());
        let start = Arc::new(std::sync::Barrier::new(2));
        let changes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&changes);
        let writer = {
            let source = Arc::clone(&source);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                replace_and_wait(&source, vec![(RowKey(3), row("C"))]);
            })
        };

        start.wait();
        let binding = TableDataSource::subscribe_and_snapshot(
            source.as_ref(),
            Arc::new(move |change| sink.lock().unwrap().push(change)),
        )
        .unwrap();
        writer.join().unwrap();

        let in_initial = binding.snapshot.revisions().content > 0;
        eventually("the replace in the snapshot or at the listener", || {
            in_initial
                || changes.lock().unwrap().iter().any(|change| {
                    matches!(
                        change,
                        TableChangeSet::Data(change) if change.revisions.content > 0
                    )
                })
        });
    }
}

#[test]
fn column_subscribe_and_snapshot_accounts_for_racing_publish() {
    const ITERATIONS: usize = 256;
    for _ in 0..ITERATIONS {
        let source = Arc::new(three_column_source());
        let start = Arc::new(std::sync::Barrier::new(2));
        let changes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&changes);
        let writer = {
            let source = Arc::clone(&source);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                source
                    .controls()
                    .replace_descriptors(restyled_three_descriptors())
                    .unwrap();
            })
        };

        start.wait();
        let binding = TableColumnSource::subscribe_and_snapshot(
            source.as_ref(),
            Arc::new(move |change| sink.lock().unwrap().push(change)),
        )
        .unwrap();
        writer.join().unwrap();

        let in_initial = binding.snapshot.revisions().content > 0;
        let in_change = changes.lock().unwrap().iter().any(|change| {
            matches!(
                change,
                TableChangeSet::Columns(change) if change.revisions.content > 0
            )
        });
        assert!(in_initial || in_change);
    }
}

fn ready_descriptor(
    snapshot: &dyn TableColumnSnapshot<Row, Col>,
    index: TableIndex,
) -> Arc<TableColumnDescriptor<Row, Col>> {
    match snapshot.descriptor(index) {
        TableLoadState::Ready(descriptor) => descriptor,
        other => panic!("expected ready descriptor, got {other:?}"),
    }
}

#[test]
fn row_and_column_keys_survive_source_owned_reorder() {
    let columns = three_column_source();
    let before = columns.snapshot().revisions();
    assert_eq!(
        columns.snapshot().column_key(TableIndex::ZERO),
        TableLoadState::Ready(Col::A)
    );
    assert_eq!(
        columns.request_reorder(ReorderRequest {
            token: IntentToken::new(7).unwrap(),
            column: Col::C,
            before: Some(Col::A),
        }),
        IntentReceipt::committed(IntentToken::new(7).unwrap()),
    );
    let snapshot = columns.snapshot();
    assert_eq!(
        snapshot.column_key(TableIndex::ZERO),
        TableLoadState::Ready(Col::C)
    );
    assert_eq!(snapshot.display_index_of(&Col::A), Some(TableIndex::new(1)));
    assert_eq!(snapshot.display_index_of(&Col::B), Some(TableIndex::new(2)));
    let after = snapshot.revisions();
    assert_eq!(after.order, before.order + 1);
    assert_eq!(after.content, before.content);
    assert_eq!(after.schema, before.schema);
    assert_eq!(after.metrics, before.metrics);
    assert_eq!(
        ready_descriptor(&*snapshot, TableIndex::ZERO).key(),
        &Col::C
    );
}

#[test]
fn same_membership_row_reorder_changes_only_ordering_revision() {
    let source = two_row_source();
    let before = source.snapshot().revisions();
    replace_and_wait(&source, vec![(RowKey(2), row("B")), (RowKey(1), row("A"))]);
    let after = source.snapshot().revisions();
    assert_eq!(after.content, before.content);
    assert_eq!(after.ordering, before.ordering + 1);
    assert_eq!(after.universe, before.universe);
}

#[test]
fn exact_data_revision_transitions_follow_membership_order_and_values() {
    let source = two_row_source();
    let before = source.snapshot().revisions();
    replace_and_wait(
        &source,
        vec![(RowKey(1), row("A2")), (RowKey(2), row("B2"))],
    );
    let values = source.snapshot().revisions();
    assert_eq!(values.content, before.content + 1);
    assert_eq!(values.ordering, before.ordering);
    assert_eq!(values.universe, before.universe);

    replace_and_wait(&source, vec![(RowKey(3), row("C")), (RowKey(4), row("D"))]);
    let membership = source.snapshot().revisions();
    assert_eq!(membership.content, values.content + 1);
    assert_eq!(membership.ordering, values.ordering + 1);
    assert_eq!(membership.universe, values.universe + 1);
}

#[test]
fn from_rows_projects_keys_and_replace_rows_requires_projected_source() {
    let source = InMemoryTableDataSource::<Row, RowKey, Col>::from_rows(
        sync_runtime(),
        vec![row("A"), row("B")],
        Arc::new(|row| RowKey(u64::from(row.symbol.as_bytes()[0]))),
    )
    .unwrap();
    let projected = source.snapshot();
    assert_eq!(projected.row_count(), TableIndex::new(2));
    assert_eq!(
        projected
            .row_for_key(&RowKey(66))
            .map(|row| row.symbol.as_ref()),
        Some("B")
    );
    assert_eq!(
        settle_blocking(&source.replace_rows(row_token(), vec![row("C")])),
        IntentState::Committed
    );
    assert_eq!(
        source.snapshot().row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(67))
    );

    let explicit = two_row_source();
    let before = explicit.snapshot().revisions();
    assert!(matches!(
        explicit.replace_rows(row_token(), vec![row("C")]),
        IntentReceipt::Rejected { error, .. } if error.kind == TableErrorKind::InvalidSource
    ));
    assert_eq!(explicit.snapshot().revisions(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sort_uses_stable_column_comparator_and_changes_only_ordering() {
    let source = two_row_source_on(async_runtime());
    source
        .register_comparator(
            Col::A,
            Arc::new(|left, right| left.symbol.cmp(&right.symbol)),
        )
        .unwrap();
    let before = source.snapshot().revisions();
    let token = IntentToken::new(8).unwrap();
    let receipt = source.request_sort(SortRequest::single(
        Col::A,
        SortDirection::Descending,
        token,
    ));
    assert!(
        matches!(receipt, IntentReceipt::Accepted { token: accepted, .. } if accepted == token)
    );
    assert_eq!(settled(&receipt).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.revisions().content, before.content);
    assert_eq!(snapshot.revisions().universe, before.universe);
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(2))
    );
    assert_eq!(
        snapshot.row_for_key(&RowKey(1)).unwrap().symbol.as_ref(),
        "A"
    );
    assert_eq!(
        snapshot.row_for_key(&RowKey(2)).unwrap().symbol.as_ref(),
        "B"
    );
    assert_eq!(snapshot.committed_state().sort[0].column, Col::A);
}

#[test]
fn resize_request_targets_key_not_display_index() {
    let columns = three_column_source();
    columns.request_reorder(ReorderRequest::move_before(
        Col::C,
        Col::A,
        IntentToken::new(1).unwrap(),
    ));
    let before = columns.snapshot().revisions();
    columns.request_resize(ResizeRequest {
        token: IntentToken::new(2).unwrap(),
        column: Col::A,
        width: 240.0,
    });
    let snapshot = columns.snapshot();
    assert_eq!(snapshot.display_index_of(&Col::A), Some(TableIndex::new(1)));
    assert_eq!(
        ready_descriptor(&*snapshot, TableIndex::new(1)).width(),
        ColumnWidth::fixed(240.0).unwrap()
    );
    assert_eq!(
        ready_descriptor(&*snapshot, TableIndex::ZERO).key(),
        &Col::C
    );
    let after = snapshot.revisions();
    assert_eq!(after.metrics, before.metrics + 1);
    assert_eq!(after.order, before.order);
    assert_eq!(after.content, before.content);
    assert_eq!(after.schema, before.schema);
}

#[test]
fn resize_preview_and_commit_share_the_descriptor_owned_minimum_without_a_maximum() {
    let columns = three_column_source();
    let snapshot = columns.snapshot();
    let committed_layout = snapshot.layout_for(500.0).unwrap();
    let preview = snapshot
        .layout_for_resize_preview(
            committed_layout.constraint_width,
            &Col::A,
            TableIndex::ZERO,
            1.0,
        )
        .unwrap();
    assert_eq!(preview.metrics.extent_at(TableIndex::ZERO).unwrap(), 24.0);

    let token = IntentToken::new(3).unwrap();
    assert_eq!(
        columns.request_resize(ResizeRequest {
            token,
            column: Col::A,
            width: 1.0,
        }),
        IntentReceipt::committed(token),
    );
    let committed = columns.snapshot();
    assert_eq!(
        committed.metrics().extent_at(TableIndex::ZERO).unwrap(),
        24.0
    );

    let huge = 1.0e200;
    let committed_layout = committed.layout_for(huge).unwrap();
    let preview = committed
        .layout_for_resize_preview(
            committed_layout.constraint_width,
            &Col::A,
            TableIndex::ZERO,
            huge,
        )
        .unwrap();
    assert_eq!(
        preview.metrics.extent_at(TableIndex::ZERO).unwrap(),
        f64::from(f32::MAX)
    );
}

#[test]
fn dropped_change_subscription_receives_no_later_events() {
    let source = two_row_source();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let subscription = source
        .subscribe_and_snapshot(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap()
        .subscription;
    // A fence listener stays subscribed. Changes dispatch in sequence
    // order, so once it sees the third change, every call for the second
    // one has returned.
    let fence = Arc::new(AtomicUsize::new(0));
    let fence_calls = Arc::clone(&fence);
    let _fence = source
        .subscribe_and_snapshot(Arc::new(move |_| {
            fence_calls.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap()
        .subscription;
    replace_and_wait(&source, vec![(RowKey(3), row("C"))]);
    eventually("the first change at the listener", || {
        calls.load(Ordering::SeqCst) == 1
    });
    drop(subscription);
    replace_and_wait(&source, vec![(RowKey(4), row("D"))]);
    replace_and_wait(&source, vec![(RowKey(5), row("E"))]);
    eventually("the third change at the fence", || {
        fence.load(Ordering::SeqCst) == 3
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn change_listener_can_reenter_source_mutation_without_deadlock() {
    let source = Arc::new(two_row_source());
    let callback_source = Arc::clone(&source);
    let reentered = Arc::new(AtomicBool::new(false));
    let callback_reentered = Arc::clone(&reentered);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |_| {
            if !callback_reentered.swap(true, Ordering::AcqRel) {
                let _ = callback_source.replace(row_token(), vec![(RowKey(4), row("D"))]);
            }
        }))
        .unwrap()
        .subscription;
    replace_and_wait(&source, vec![(RowKey(3), row("C"))]);
    eventually("the listener's replace to commit", || {
        source.snapshot().row_key(TableIndex::ZERO) == TableLoadState::Ready(RowKey(4))
    });
    assert!(reentered.load(Ordering::Acquire));
}

#[test]
fn reentrant_publication_preserves_sequence_order_for_every_listener() {
    let source = Arc::new(two_row_source());
    let nested_started = Arc::new(AtomicBool::new(false));
    let first_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let second_seen = Arc::new(std::sync::Mutex::new(Vec::new()));

    let subscribe = |seen: Arc<std::sync::Mutex<Vec<u64>>>| {
        let callback_source = Arc::clone(&source);
        let callback_started = Arc::clone(&nested_started);
        source
            .subscribe_and_snapshot(Arc::new(move |change| {
                let TableChangeSet::Data(change) = change else {
                    panic!("data source emitted a column change");
                };
                seen.lock().unwrap().push(change.sequence);
                if !callback_started.swap(true, Ordering::AcqRel) {
                    let _ = callback_source.replace(row_token(), vec![(RowKey(4), row("D"))]);
                }
            }))
            .unwrap()
            .subscription
    };
    let _first = subscribe(Arc::clone(&first_seen));
    let _second = subscribe(Arc::clone(&second_seen));
    replace_and_wait(&source, vec![(RowKey(3), row("C"))]);
    eventually("both changes at both listeners", || {
        first_seen.lock().unwrap().len() == 2 && second_seen.lock().unwrap().len() == 2
    });

    assert_eq!(*first_seen.lock().unwrap(), vec![1, 2]);
    assert_eq!(*second_seen.lock().unwrap(), vec![1, 2]);
}

#[test]
fn two_committed_replaces_dispatch_in_committed_sequence_order() {
    let source = InMemoryTableDataSource::<Row, RowKey, Col>::new_with_paused_worker(
        sync_runtime(),
        vec![(RowKey(1), row("A")), (RowKey(2), row("B"))],
    )
    .unwrap();
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            let TableChangeSet::Data(change) = change else {
                panic!("data source emitted a column change");
            };
            sink.lock().unwrap().push(change.sequence);
        }))
        .unwrap()
        .subscription;
    // Each drain commits on this thread and runs the listener before it
    // returns, so the first replace commits before the second is admitted.
    let first = source.replace(row_token(), vec![(RowKey(3), row("R3"))]);
    source.drain_worker_inline();
    let second = source.replace(row_token(), vec![(RowKey(4), row("R4"))]);
    source.drain_worker_inline();
    assert_eq!(
        [pending_state(&first), pending_state(&second)],
        [IntentState::Committed, IntentState::Committed]
    );
    assert_eq!(*observed.lock().unwrap(), vec![1, 2]);
}

#[test]
fn racing_replaces_commit_or_supersede_and_dispatch_in_order() {
    let source = Arc::new(two_row_source());
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            let TableChangeSet::Data(change) = change else {
                panic!("data source emitted a column change");
            };
            sink.lock().unwrap().push(change.sequence);
        }))
        .unwrap()
        .subscription;
    let start = Arc::new(std::sync::Barrier::new(3));
    let workers = [3_u64, 4]
        .into_iter()
        .map(|key| {
            let source = Arc::clone(&source);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                settle_blocking(
                    &source.replace(row_token(), vec![(RowKey(key), row(&format!("R{key}")))]),
                )
            })
        })
        .collect::<Vec<_>>();
    start.wait();
    let states = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    // The worker commits one replace at a time; the later admission may
    // supersede the earlier one before the worker captures it.
    assert!(
        states.iter().all(|state| matches!(
            state,
            IntentState::Committed | IntentState::Superseded { .. }
        )),
        "{states:?}"
    );
    let committed = u64::try_from(
        states
            .iter()
            .filter(|state| **state == IntentState::Committed)
            .count(),
    )
    .unwrap();
    assert!(committed >= 1, "{states:?}");
    let expected = (1..=committed).collect::<Vec<_>>();
    eventually("every commit at the listener", || {
        observed.lock().unwrap().len() == expected.len()
    });
    assert_eq!(*observed.lock().unwrap(), expected);
}

#[test]
fn unknown_column_key_rejects_intent_without_mutating_snapshot() {
    let columns = three_column_source();
    let before = columns.snapshot();
    let receipt = columns.request_resize(ResizeRequest {
        token: IntentToken::new(9).unwrap(),
        column: Col::Missing,
        width: 180.0,
    });
    assert!(matches!(
        receipt,
        IntentReceipt::Rejected {
            token,
            error: TableDataError {
                kind: TableErrorKind::InvalidSource,
                ..
            },
        } if token == IntentToken::new(9).unwrap()
    ));
    let after = columns.snapshot();
    assert_eq!(after.revisions(), before.revisions());
    assert_eq!(after.display_index_of(&Col::Missing), None);
}

#[test]
fn column_capabilities_reject_resize_and_reorder_without_mutation() {
    let columns = InMemoryTableColumnSource::new(
        sync_runtime(),
        vec![
            TableColumnDescriptor::<Row, Col>::text(
                Col::A,
                "A",
                ColumnWidth::fixed(100.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<Row, Col>::text(
                Col::B,
                "B",
                ColumnWidth::fixed(100.0).unwrap(),
                ColumnCapabilities::default(),
            ),
        ],
    )
    .unwrap();
    let before = columns.snapshot();
    let resize = IntentToken::new(47).unwrap();
    assert!(matches!(
        columns.request_resize(ResizeRequest {
            token: resize,
            column: Col::A,
            width: 200.0,
        }),
        IntentReceipt::Rejected { token, .. } if token == resize
    ));
    let reorder = IntentToken::new(48).unwrap();
    assert!(matches!(
        columns.request_reorder(ReorderRequest::move_before(Col::B, Col::A, reorder)),
        IntentReceipt::Rejected { token, .. } if token == reorder
    ));
    let after = columns.snapshot();
    assert!(Arc::ptr_eq(&before, &after));
}

#[test]
fn descriptor_and_width_batches_publish_atomically_with_exact_revisions() {
    let columns = three_column_source();
    let controls = columns.controls();
    let before = columns.snapshot().revisions();
    controls
        .replace_width_overrides(Arc::from([(Col::A, 210.0), (Col::C, 170.0)]))
        .unwrap();
    let resized = columns.snapshot().revisions();
    assert_eq!(resized.metrics, before.metrics + 1);
    assert_eq!(resized.content, before.content);
    columns.request_reorder(ReorderRequest::move_before(
        Col::C,
        Col::A,
        IntentToken::new(31).unwrap(),
    ));
    let reordered = columns.snapshot().revisions();
    controls
        .replace_descriptors(restyled_three_descriptors())
        .unwrap();
    let restyled = columns.snapshot().revisions();
    assert_eq!(restyled.content, reordered.content + 1);
    assert_eq!(restyled.order, reordered.order);
    assert_eq!(restyled.metrics, reordered.metrics);
    assert_eq!(
        columns.snapshot().column_key(TableIndex::ZERO),
        TableLoadState::Ready(Col::C)
    );
    controls.replace_width_overrides(Arc::from([])).unwrap();
    assert_eq!(
        columns.snapshot().revisions().metrics,
        reordered.metrics + 1
    );
    let reset = columns.snapshot();
    assert!(columns.width_overrides().is_empty());
    assert_eq!(
        ready_descriptor(&*reset, reset.display_index_of(&Col::A).unwrap()).width(),
        ColumnWidth::fixed(100.0).unwrap()
    );
}

#[test]
fn descriptor_membership_replacement_uses_input_schema_order() {
    let columns = three_column_source();
    let controls = columns.controls();
    let before = columns.snapshot();
    let retained_a = ready_descriptor(&*before, TableIndex::ZERO)
        .as_ref()
        .clone();
    let retained_c = ready_descriptor(&*before, TableIndex::new(2))
        .as_ref()
        .clone();
    controls
        .replace_descriptors(vec![retained_c, retained_a])
        .unwrap();
    let snapshot = columns.snapshot();
    assert_eq!(
        snapshot.column_key(TableIndex::ZERO),
        TableLoadState::Ready(Col::C)
    );
    assert_eq!(
        snapshot.column_key(TableIndex::new(1)),
        TableLoadState::Ready(Col::A)
    );
    assert_eq!(snapshot.revisions().schema, 1);
    assert_eq!(snapshot.revisions().order, 1);
    assert_eq!(snapshot.revisions().metrics, 0);
    assert_eq!(snapshot.revisions().content, 0);
}

#[test]
fn mixed_schema_replacement_classifies_retained_content_and_width_changes() {
    let columns = three_column_source();
    let before = columns.snapshot().revisions();
    let snapshot = columns.snapshot();
    let retained_a = ready_descriptor(&*snapshot, TableIndex::ZERO)
        .with_width(ColumnWidth::fixed(175.0).unwrap());
    let retained_c = TableColumnDescriptor::text(
        Col::C,
        "C restyled",
        ready_descriptor(&*snapshot, TableIndex::new(2)).width(),
        ready_descriptor(&*snapshot, TableIndex::new(2)).capabilities(),
    );

    columns
        .controls()
        .replace_descriptors(vec![retained_c, retained_a])
        .unwrap();

    let after = columns.snapshot().revisions();
    assert_eq!(after.schema, before.schema + 1);
    assert_eq!(after.order, before.order + 1);
    assert_eq!(after.content, before.content + 1);
    assert_eq!(after.metrics, before.metrics + 1);
}

#[test]
fn same_schema_base_width_replacement_changes_content_and_metrics_revisions() {
    let columns = three_column_source();
    let before = columns.snapshot().revisions();
    let controls = columns.controls();
    let snapshot = columns.snapshot();
    let mut replacement = (0_u64..3)
        .map(|index| {
            ready_descriptor(&*snapshot, TableIndex::new(index))
                .as_ref()
                .clone()
        })
        .collect::<Vec<_>>();
    replacement[1] = replacement[1].with_width(ColumnWidth::fixed(250.0).unwrap());
    controls.replace_descriptors(replacement).unwrap();
    let after = columns.snapshot().revisions();
    assert_eq!(after.metrics, before.metrics + 1);
    assert_eq!(after.schema, before.schema);
    assert_eq!(after.order, before.order);
    assert_eq!(after.content, before.content + 1);
}

#[test]
fn descriptor_control_rebuild_accepts_a_new_flex_breakpoint_and_preserves_old_snapshot() {
    let columns = three_column_source();
    let old = columns.snapshot();
    let old_descriptor = ready_descriptor(&*old, TableIndex::ZERO);
    let mut replacement = (0_u64..3)
        .map(|index| {
            ready_descriptor(&*old, TableIndex::new(index))
                .as_ref()
                .clone()
        })
        .collect::<Vec<_>>();
    replacement[0] = replacement[0].with_width(ColumnWidth::flex(7.0, 19.0).unwrap());
    columns.controls().replace_descriptors(replacement).unwrap();
    let updated = columns.snapshot();
    assert_eq!(old_descriptor.width(), ColumnWidth::fixed(100.0).unwrap());
    assert_eq!(
        ready_descriptor(&*updated, TableIndex::ZERO).width(),
        ColumnWidth::flex(7.0, 19.0).unwrap()
    );
    assert_eq!(updated.revisions().metrics, old.revisions().metrics + 1);
    assert_eq!(updated.revisions().content, old.revisions().content + 1);
    assert!(
        updated
            .layout_for(500.0)
            .unwrap()
            .total_estimate
            .is_finite()
    );
}

#[test]
fn resize_preview_is_sparse_key_checked_and_does_not_mutate_committed_layout_cache() {
    let columns = three_column_source();
    let snapshot = columns.snapshot();
    let committed = snapshot.layout_for(500.0).unwrap();
    let preview = snapshot
        .layout_for_resize_preview(
            committed.constraint_width,
            &Col::B,
            TableIndex::new(1),
            220.0,
        )
        .unwrap();

    assert_eq!(preview.revisions, committed.revisions);
    assert_eq!(preview.metrics.extent_at(TableIndex::ZERO).unwrap(), 100.0);
    assert_eq!(
        preview.metrics.extent_at(TableIndex::new(1)).unwrap(),
        220.0
    );
    assert_eq!(
        preview.metrics.extent_at(TableIndex::new(2)).unwrap(),
        140.0
    );
    assert_eq!(preview.total_estimate, 460.0);
    assert!(matches!(
        snapshot.layout_for_resize_preview(
            committed.constraint_width,
            &Col::B,
            TableIndex::ZERO,
            220.0,
        ),
        Err(TableDataError {
            kind: TableErrorKind::StaleIntent,
            ..
        })
    ));

    let committed_again = snapshot.layout_for(500.0).unwrap();
    assert!(committed_again.metrics.same_state(&committed.metrics));
    assert_eq!(
        committed_again
            .metrics
            .extent_at(TableIndex::new(1))
            .unwrap(),
        120.0
    );
}

#[test]
fn resize_preview_persistently_resolves_flex_siblings_without_publishing_or_caching() {
    let capabilities = ColumnCapabilities {
        sortable: false,
        resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
        reorderable: false,
        row_header: false,
    };
    let columns = InMemoryTableColumnSource::new(
        sync_runtime(),
        vec![
            TableColumnDescriptor::<Row, Col>::text(
                Col::A,
                "A",
                ColumnWidth::flex(1.0, 50.0).unwrap(),
                capabilities,
            ),
            TableColumnDescriptor::text(
                Col::B,
                "B",
                ColumnWidth::fixed(100.0).unwrap(),
                capabilities,
            ),
            TableColumnDescriptor::text(
                Col::C,
                "C",
                ColumnWidth::flex(1.0, 50.0).unwrap(),
                capabilities,
            ),
        ],
    )
    .unwrap();
    let snapshot = columns.snapshot();
    let committed = snapshot.layout_for(500.0).unwrap();
    assert_eq!(
        committed.metrics.extent_at(TableIndex::ZERO).unwrap(),
        200.0
    );
    assert_eq!(
        committed.metrics.extent_at(TableIndex::new(1)).unwrap(),
        100.0
    );
    assert_eq!(
        committed.metrics.extent_at(TableIndex::new(2)).unwrap(),
        200.0
    );

    let preview = snapshot
        .layout_for_resize_preview(500.0, &Col::B, TableIndex::new(1), 200.0)
        .unwrap();
    assert_eq!(preview.revisions, committed.revisions);
    assert_eq!(preview.metrics.extent_at(TableIndex::ZERO).unwrap(), 150.0);
    assert_eq!(
        preview.metrics.extent_at(TableIndex::new(1)).unwrap(),
        200.0
    );
    assert_eq!(
        preview.metrics.extent_at(TableIndex::new(2)).unwrap(),
        150.0
    );
    assert_eq!(preview.total_estimate, 500.0);
    assert_eq!(snapshot.revisions(), committed.revisions);

    let committed_again = snapshot.layout_for(500.0).unwrap();
    assert!(committed_again.metrics.same_state(&committed.metrics));
    assert_eq!(
        committed_again
            .metrics
            .extent_at(TableIndex::new(1))
            .unwrap(),
        100.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn intrinsic_measurements_are_max_folded_by_stable_key() {
    let columns = InMemoryTableColumnSource::new(
        async_runtime(),
        vec![TableColumnDescriptor::<Row, Col>::text(
            Col::A,
            "A",
            ColumnWidth::intrinsic(40.0, 300.0).unwrap(),
            ColumnCapabilities::default(),
        )],
    )
    .unwrap();
    let before = columns.snapshot().revisions();
    columns
        .try_submit_measurements(measurement_batch(
            before,
            Arc::from([
                ColumnMeasurement {
                    key: Col::A,
                    index: TableIndex::ZERO,
                    extent: 180.0,
                },
                ColumnMeasurement {
                    key: Col::A,
                    index: TableIndex::ZERO,
                    extent: 120.0,
                },
            ]),
        ))
        .unwrap();
    columns
        .wait_for_revision(|revisions| revisions.metrics == before.metrics + 1)
        .await;
    let snapshot = columns.snapshot();
    assert_eq!(
        snapshot.metrics().extent_at(TableIndex::ZERO).unwrap(),
        180.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_measurement_rejects_order_aba_even_when_key_and_index_match_again() {
    let capabilities = ColumnCapabilities {
        reorderable: true,
        ..ColumnCapabilities::default()
    };
    let columns = InMemoryTableColumnSource::new_with_paused_worker(
        async_runtime(),
        vec![
            TableColumnDescriptor::<Row, Col>::text(
                Col::A,
                "A",
                ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
                capabilities,
            ),
            TableColumnDescriptor::<Row, Col>::text(
                Col::B,
                "B",
                ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
                capabilities,
            ),
        ],
    )
    .unwrap();
    let stale_revisions = columns.snapshot().revisions();
    columns
        .try_submit_measurements(measurement_batch(
            stale_revisions,
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 90.0,
            }]),
        ))
        .unwrap();

    columns.request_reorder(ReorderRequest::move_before(
        Col::B,
        Col::A,
        IntentToken::fresh().unwrap(),
    ));
    columns.request_reorder(ReorderRequest::move_before(
        Col::A,
        Col::B,
        IntentToken::fresh().unwrap(),
    ));
    let current = columns.snapshot();
    assert_eq!(current.revisions().order, stale_revisions.order + 2);
    assert_eq!(
        current.column_key(TableIndex::ZERO),
        TableLoadState::Ready(Col::A)
    );
    columns
        .try_submit_measurements(measurement_batch(
            current.revisions(),
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 70.0,
            }]),
        ))
        .unwrap();

    columns.resume_worker_dequeue();
    columns
        .wait_for_revision(|revisions| revisions.metrics == 1)
        .await;
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        70.0,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_measurement_rejects_stale_descriptor_content_origin() {
    let descriptor = |label| {
        TableColumnDescriptor::<Row, Col>::text(
            Col::A,
            label,
            ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
            ColumnCapabilities::default(),
        )
    };
    let columns =
        InMemoryTableColumnSource::new_with_paused_worker(async_runtime(), vec![descriptor("A")])
            .unwrap();
    let stale_revisions = columns.snapshot().revisions();
    columns
        .try_submit_measurements(measurement_batch(
            stale_revisions,
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 90.0,
            }]),
        ))
        .unwrap();

    columns
        .controls()
        .replace_descriptors(vec![descriptor("renamed A")])
        .unwrap();
    let current = columns.snapshot();
    assert_eq!(current.revisions().content, stale_revisions.content + 1);
    columns
        .try_submit_measurements(measurement_batch(
            current.revisions(),
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 70.0,
            }]),
        ))
        .unwrap();

    columns.resume_worker_dequeue();
    columns
        .wait_for_revision(|revisions| revisions.metrics == 1)
        .await;
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        70.0,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_measurement_rejects_width_policy_eligibility_aba() {
    let intrinsic = TableColumnDescriptor::<Row, Col>::text(
        Col::A,
        "A",
        ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
        ColumnCapabilities::default(),
    );
    let fixed = intrinsic.with_width(ColumnWidth::fixed(20.0).unwrap());
    let columns =
        InMemoryTableColumnSource::new_with_paused_worker(async_runtime(), vec![intrinsic.clone()])
            .unwrap();
    let stale_revisions = columns.snapshot().revisions();
    columns
        .try_submit_measurements(measurement_batch(
            stale_revisions,
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 100.0,
            }]),
        ))
        .unwrap();

    let controls = columns.controls();
    controls.replace_descriptors(vec![fixed]).unwrap();
    controls.replace_descriptors(vec![intrinsic]).unwrap();
    let current = columns.snapshot();
    assert_eq!(current.revisions().content, stale_revisions.content + 2);
    assert_eq!(current.revisions().metrics, stale_revisions.metrics + 2);
    columns
        .try_submit_measurements(measurement_batch(
            current.revisions(),
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 70.0,
            }]),
        ))
        .unwrap();

    columns.resume_worker_dequeue();
    columns
        .wait_for_revision(|revisions| revisions.metrics == stale_revisions.metrics + 3)
        .await;
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        70.0,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_measurement_rejects_schema_aba_even_when_key_and_index_match_again() {
    let descriptors = |second| {
        vec![
            TableColumnDescriptor::<Row, Col>::text(
                Col::A,
                "A",
                ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<Row, Col>::text(
                second,
                "second",
                ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
                ColumnCapabilities::default(),
            ),
        ]
    };
    let columns =
        InMemoryTableColumnSource::new_with_paused_worker(async_runtime(), descriptors(Col::B))
            .unwrap();
    let stale_revisions = columns.snapshot().revisions();
    columns
        .try_submit_measurements(measurement_batch(
            stale_revisions,
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 90.0,
            }]),
        ))
        .unwrap();

    let controls = columns.controls();
    controls.replace_descriptors(descriptors(Col::C)).unwrap();
    controls.replace_descriptors(descriptors(Col::B)).unwrap();
    let current = columns.snapshot();
    assert_eq!(current.revisions().schema, stale_revisions.schema + 2);
    assert_eq!(
        current.column_key(TableIndex::ZERO),
        TableLoadState::Ready(Col::A)
    );
    columns
        .try_submit_measurements(measurement_batch(
            current.revisions(),
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 70.0,
            }]),
        ))
        .unwrap();

    columns.resume_worker_dequeue();
    columns
        .wait_for_revision(|revisions| revisions.metrics == 1)
        .await;
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        70.0,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_measurement_remains_valid_across_metrics_only_revision() {
    let columns = InMemoryTableColumnSource::new_with_paused_worker(
        async_runtime(),
        vec![TableColumnDescriptor::<Row, Col>::text(
            Col::A,
            "A",
            ColumnWidth::intrinsic(20.0, 200.0).unwrap(),
            ColumnCapabilities {
                resize_bounds: Some(ColumnResizeBounds::new(10.0, None).unwrap()),
                ..ColumnCapabilities::default()
            },
        )],
    )
    .unwrap();
    let origin = columns.snapshot().revisions();
    columns
        .try_submit_measurements(measurement_batch(
            origin,
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 80.0,
            }]),
        ))
        .unwrap();

    columns
        .controls()
        .replace_width_overrides(Arc::from([(Col::A, 120.0)]))
        .unwrap();
    let overridden = columns.snapshot();
    assert_eq!(overridden.revisions().metrics, origin.metrics + 1);
    assert!(ColumnMeasurementOrigin::from_revisions(origin).matches(overridden.revisions()));
    columns.resume_worker_dequeue();
    while columns.intrinsic_measurement(&Col::A) != Some(80.0) {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        120.0,
    );

    columns
        .controls()
        .replace_width_overrides(Arc::from([]))
        .unwrap();
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        80.0,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fixed_override_masks_intrinsic_publication_but_reset_reveals_latest_measurement() {
    let columns = InMemoryTableColumnSource::new(
        async_runtime(),
        vec![TableColumnDescriptor::<Row, Col>::text(
            Col::A,
            "A",
            ColumnWidth::intrinsic(40.0, 300.0).unwrap(),
            ColumnCapabilities {
                resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
                ..ColumnCapabilities::default()
            },
        )],
    )
    .unwrap();
    columns
        .controls()
        .replace_width_overrides(Arc::from([(Col::A, 200.0)]))
        .unwrap();
    let observed = Arc::new(AtomicUsize::new(0));
    let sink = Arc::clone(&observed);
    let _subscription = columns
        .subscribe_and_snapshot(Arc::new(move |_| {
            sink.fetch_add(1, Ordering::AcqRel);
        }))
        .unwrap()
        .subscription;
    let before = columns.snapshot();
    let before_revisions = before.revisions();
    let before_metrics = before.metrics();

    columns
        .try_submit_measurements(measurement_batch(
            before_revisions,
            Arc::from([ColumnMeasurement {
                key: Col::A,
                index: TableIndex::ZERO,
                extent: 180.0,
            }]),
        ))
        .unwrap();
    while columns.intrinsic_measurement(&Col::A) != Some(180.0) {
        tokio::task::yield_now().await;
    }

    let masked = columns.snapshot();
    assert_eq!(masked.revisions(), before_revisions);
    assert!(masked.metrics().same_state(&before_metrics));
    assert_eq!(masked.metrics().extent_at(TableIndex::ZERO).unwrap(), 200.0);
    assert_eq!(observed.load(Ordering::Acquire), 0);

    columns
        .controls()
        .replace_width_overrides(Arc::from([]))
        .unwrap();
    let revealed = columns.snapshot();
    assert_eq!(revealed.revisions().metrics, before_revisions.metrics + 1);
    assert_eq!(
        revealed.metrics().extent_at(TableIndex::ZERO).unwrap(),
        180.0
    );
    assert_eq!(observed.load(Ordering::Acquire), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_than_eight_measurement_ranges_publish_a_reset() {
    let descriptors = (0_u64..9)
        .map(|key| {
            TableColumnDescriptor::<u64, u64>::text(
                key,
                key.to_string(),
                ColumnWidth::intrinsic(10.0, 200.0).unwrap(),
                ColumnCapabilities::default(),
            )
        })
        .collect();
    let columns = InMemoryTableColumnSource::new(async_runtime(), descriptors).unwrap();
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    let _subscription = columns
        .subscribe_and_snapshot(Arc::new(move |change| {
            sink.lock().unwrap().push(change);
        }))
        .unwrap()
        .subscription;
    let before = columns.snapshot().revisions();
    let measurements = (0_u64..9)
        .map(|key| ColumnMeasurement {
            key,
            index: TableIndex::new(key),
            extent: 20.0 + key as f64,
        })
        .collect::<Vec<_>>();
    columns
        .try_submit_measurements(measurement_batch(before, measurements))
        .unwrap();
    columns
        .wait_for_revision(|revisions| revisions.metrics == before.metrics + 1)
        .await;
    while observed.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        observed.lock().unwrap().last(),
        Some(TableChangeSet::Columns(ColumnChangeSet {
            kind: ColumnChangeKind::Reset,
            ..
        }))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_measurements_for_one_key_publish_one_bounded_range() {
    let columns = InMemoryTableColumnSource::new(
        async_runtime(),
        vec![TableColumnDescriptor::<u64, u64>::text(
            0,
            "A",
            ColumnWidth::intrinsic(10.0, 200.0).unwrap(),
            ColumnCapabilities::default(),
        )],
    )
    .unwrap();
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    let _subscription = columns
        .subscribe_and_snapshot(Arc::new(move |change| {
            sink.lock().unwrap().push(change);
        }))
        .unwrap()
        .subscription;
    let measurements = (0_u64..9)
        .map(|offset| ColumnMeasurement {
            key: 0,
            index: TableIndex::ZERO,
            extent: 20.0 + offset as f64,
        })
        .collect::<Vec<_>>();
    columns
        .try_submit_measurements(measurement_batch(
            columns.snapshot().revisions(),
            measurements,
        ))
        .unwrap();
    columns
        .wait_for_revision(|revision| revision.metrics == 1)
        .await;
    while observed.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        observed.lock().unwrap().last(),
        Some(TableChangeSet::Columns(ColumnChangeSet {
            kind: ColumnChangeKind::Metrics(ranges),
            ..
        })) if ranges.len() == 1
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saturated_measurement_mailbox_retries_without_snapshot_mutation() {
    let columns = InMemoryTableColumnSource::new_with_paused_worker(
        async_runtime(),
        vec![TableColumnDescriptor::<u64, u64>::text(
            0,
            "A",
            ColumnWidth::intrinsic(10.0, 200.0).unwrap(),
            ColumnCapabilities::default(),
        )],
    )
    .unwrap();
    let before = columns.snapshot();
    for key in 10_u64..18 {
        columns
            .try_submit_measurements(measurement_batch(
                before.revisions(),
                Arc::from([ColumnMeasurement {
                    key,
                    index: TableIndex::ZERO,
                    extent: 20.0,
                }]),
            ))
            .unwrap();
    }
    let valid = measurement_batch(
        before.revisions(),
        Arc::from([ColumnMeasurement {
            key: 0,
            index: TableIndex::ZERO,
            extent: 80.0,
        }]),
    );
    let error = columns.try_submit_measurements(valid.clone()).unwrap_err();
    assert_eq!(error.kind, TableErrorKind::WouldBlock);
    assert!(Arc::ptr_eq(&before, &columns.snapshot()));

    columns.resume_worker_dequeue();
    while columns.measurement_mailbox_capacity() == 0 {
        tokio::task::yield_now().await;
    }
    columns.try_submit_measurements(valid).unwrap();
    columns
        .wait_for_revision(|revision| revision.metrics == 1)
        .await;
    assert_eq!(
        columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        80.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_paused_column_source_and_controls_cancels_worker() {
    let probe;
    {
        let columns = InMemoryTableColumnSource::new_with_paused_worker(
            async_runtime(),
            vec![TableColumnDescriptor::<u64, u64>::text(
                0,
                "A",
                ColumnWidth::fixed(100.0).unwrap(),
                ColumnCapabilities::default(),
            )],
        )
        .unwrap();
        let controls = columns.controls();
        probe = columns.worker_probe();
        assert_eq!(probe.in_flight_task_count(), 1);
        drop(controls);
        drop(columns);
    }
    probe.wait_until_in_flight(0).await;
    assert_eq!(probe.in_flight_task_count(), 0);
}

#[test]
fn invalid_descriptor_and_width_batches_reject_without_partial_publish() {
    let columns = three_column_source();
    let controls = columns.controls();
    let before = columns.snapshot();
    assert!(
        controls
            .replace_width_overrides(Arc::from([(Col::A, 200.0), (Col::Missing, 50.0)]))
            .is_err()
    );
    assert_eq!(columns.snapshot().revisions(), before.revisions());

    let mut duplicate = descriptors(["A", "B", "C"]);
    duplicate.pop();
    duplicate.push(TableColumnDescriptor::text(
        Col::A,
        "duplicate",
        ColumnWidth::fixed(140.0).unwrap(),
        ColumnCapabilities::default(),
    ));
    assert!(controls.replace_descriptors(duplicate).is_err());
    assert_eq!(columns.snapshot().revisions(), before.revisions());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filter_and_page_run_off_frame_and_publish_exact_revisions() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let before = source.snapshot().revisions();
    let before_generation = source.snapshot().demand_generation();
    let release = Arc::new(AtomicBool::new(false));
    let worker_release = release.clone();
    let filter = controls.request_filter(
        IntentToken::new(10).unwrap(),
        Some(Arc::new(move |row| {
            while !worker_release.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            row.symbol.as_ref() != "B"
        })),
    );
    assert!(matches!(filter, IntentReceipt::Accepted { .. }));
    assert_eq!(source.snapshot().revisions(), before);
    release.store(true, Ordering::Release);
    source
        .wait_for_revision(|r| r.ordering == before.ordering + 1)
        .await;
    let filtered = source.snapshot().revisions();
    assert_eq!(filtered.content, before.content);
    assert_eq!(filtered.ordering, before.ordering + 1);
    assert_eq!(filtered.universe, before.universe + 1);
    assert_eq!(source.snapshot().demand_generation(), before_generation + 1);

    controls.request_page(PageRequest {
        token: IntentToken::new(11).unwrap(),
        index: 1,
        size: NonZeroU64::new(1).unwrap(),
    });
    source
        .wait_for_revision(|r| r.universe == filtered.universe + 1)
        .await;
    let paged = source.snapshot().revisions();
    assert_eq!(paged.ordering, filtered.ordering + 1);
    assert_eq!(paged.universe, filtered.universe + 1);
    assert_eq!(source.snapshot().demand_generation(), before_generation + 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filter_without_display_change_advances_query_generation_only() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let before = source.snapshot();
    let token = IntentToken::new(12).unwrap();
    let filter_receipt = controls.request_filter(token, Some(Arc::new(|_| true)));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    let after = source.snapshot();
    assert_eq!(after.revisions(), before.revisions());
    assert_eq!(after.demand_generation(), before.demand_generation() + 1);
    assert_eq!(
        after.committed_state().filter_revision,
        before.committed_state().filter_revision + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn value_replacement_preserves_committed_filter_and_filtered_display() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let token = IntentToken::new(13).unwrap();
    let filter_receipt =
        controls.request_filter(token, Some(Arc::new(|row| row.symbol.starts_with('A'))));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    let committed = source.snapshot().committed_state().clone();
    let replace = source.replace(
        row_token(),
        vec![(RowKey(1), row("A2")), (RowKey(2), row("B2"))],
    );
    assert_eq!(settled(&replace).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(1))
    );
    assert_eq!(snapshot.committed_state(), &committed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filtered_value_replacement_that_changes_membership_is_structural() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let token = IntentToken::new(14).unwrap();
    let filter_receipt =
        controls.request_filter(token, Some(Arc::new(|row| row.symbol.starts_with('A'))));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    let before = source.snapshot();
    let replace = source.replace(
        row_token(),
        vec![(RowKey(1), row("C")), (RowKey(2), row("B"))],
    );
    assert_eq!(settled(&replace).await, IntentState::Committed);
    let after = source.snapshot();
    assert_eq!(after.revisions().content, before.revisions().content + 1);
    assert_eq!(after.revisions().ordering, before.revisions().ordering + 1);
    assert_eq!(after.revisions().universe, before.revisions().universe + 1);
    assert_eq!(after.demand_generation(), before.demand_generation() + 1);
    assert_eq!(after.row_count(), TableIndex::ZERO);
}

#[test]
fn raw_same_membership_reorder_advances_demand_generation() {
    let source = two_row_source();
    let before = source.snapshot().demand_generation();
    replace_and_wait(&source, vec![(RowKey(2), row("B")), (RowKey(1), row("A"))]);
    assert_eq!(source.snapshot().demand_generation(), before + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sorted_value_replacement_that_reorders_display_advances_generation() {
    let source = two_row_source_on(async_runtime());
    source
        .register_comparator(
            Col::A,
            Arc::new(|left, right| left.symbol.cmp(&right.symbol)),
        )
        .unwrap();
    let token = IntentToken::new(15).unwrap();
    let sort_receipt =
        source.request_sort(SortRequest::single(Col::A, SortDirection::Ascending, token));
    assert_eq!(settled(&sort_receipt).await, IntentState::Committed);
    let before = source.snapshot();
    let replace = source.replace(
        row_token(),
        vec![(RowKey(1), row("Z")), (RowKey(2), row("A"))],
    );
    assert_eq!(settled(&replace).await, IntentState::Committed);
    let after = source.snapshot();
    assert_eq!(after.demand_generation(), before.demand_generation() + 1);
    assert_eq!(
        after.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(2))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filtered_page_total_pages_uses_pre_page_universe() {
    let source = InMemoryTableDataSource::<Row, RowKey, Col>::new(
        async_runtime(),
        vec![
            (RowKey(1), row("A1")),
            (RowKey(2), row("B1")),
            (RowKey(3), row("A2")),
            (RowKey(4), row("B2")),
        ],
    )
    .unwrap();
    let controls = source.controls();
    let filter = IntentToken::new(16).unwrap();
    let filter_receipt =
        controls.request_filter(filter, Some(Arc::new(|row| row.symbol.starts_with('A'))));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    let page = IntentToken::new(17).unwrap();
    let page_receipt = controls.request_page(PageRequest {
        token: page,
        index: 0,
        size: NonZeroU64::new(1).unwrap(),
    });
    assert_eq!(settled(&page_receipt).await, IntentState::Committed);
    assert_eq!(
        source
            .snapshot()
            .committed_state()
            .page
            .as_ref()
            .unwrap()
            .total_pages,
        Some(2)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_under_page_recomputes_metadata_and_uses_display_change_range() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let page = IntentToken::new(18).unwrap();
    let page_receipt = controls.request_page(PageRequest {
        token: page,
        index: 0,
        size: NonZeroU64::new(1).unwrap(),
    });
    assert_eq!(settled(&page_receipt).await, IntentState::Committed);
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            sink.lock().unwrap().push(change);
        }))
        .unwrap()
        .subscription;
    let replace = source.replace(
        row_token(),
        vec![
            (RowKey(1), row("A2")),
            (RowKey(2), row("B")),
            (RowKey(3), row("C")),
        ],
    );
    assert_eq!(settled(&replace).await, IntentState::Committed);
    eventually_async("the replace at the listener", || {
        !observed.lock().unwrap().is_empty()
    })
    .await;
    let snapshot = source.snapshot();
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
    assert_eq!(
        snapshot
            .committed_state()
            .page
            .as_ref()
            .unwrap()
            .total_pages,
        Some(3)
    );
    assert!(matches!(
        observed.lock().unwrap().last(),
        Some(TableChangeSet::Data(DataChangeSet {
            kind: DataChangeKind::Universe,
            ..
        }))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_request_from_filter_commit_retains_committed_filter() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let callback_controls = controls.clone();
    let page_token = IntentToken::new(25).unwrap();
    let requested = Arc::new(AtomicBool::new(false));
    let callback_requested = Arc::clone(&requested);
    let page_receipt = Arc::new(std::sync::Mutex::new(None));
    let callback_receipt = Arc::clone(&page_receipt);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            if matches!(
                change,
                TableChangeSet::Data(DataChangeSet {
                    kind: DataChangeKind::Universe,
                    ..
                })
            ) && !callback_requested.swap(true, Ordering::AcqRel)
            {
                let receipt = callback_controls.request_page(PageRequest {
                    token: page_token,
                    index: 0,
                    size: NonZeroU64::new(1).unwrap(),
                });
                *callback_receipt.lock().unwrap() = Some(receipt);
            }
        }))
        .unwrap()
        .subscription;
    let filter = IntentToken::new(24).unwrap();
    let filter_receipt =
        controls.request_filter(filter, Some(Arc::new(|row| row.symbol.starts_with('A'))));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    // The filter settles before listeners run; wait for the listener's page.
    let page = loop {
        let receipt = page_receipt.lock().unwrap().clone();
        if let Some(receipt) = receipt {
            break receipt;
        }
        tokio::task::yield_now().await;
    };
    assert_eq!(settled(&page).await, IntentState::Committed);
    let committed = source.snapshot().committed_state().clone();
    assert_eq!(committed.filter_revision, 1);
    assert_eq!(committed.page.as_ref().unwrap().size, 1);
    assert_eq!(source.snapshot().row_count(), TableIndex::new(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filter_under_page_tracks_the_full_filtered_universe() {
    let source = InMemoryTableDataSource::<Row, RowKey, Col>::new(
        async_runtime(),
        vec![
            (RowKey(1), row("A1")),
            (RowKey(2), row("A2")),
            (RowKey(3), row("B1")),
        ],
    )
    .unwrap();
    let controls = source.controls();
    let page = IntentToken::new(26).unwrap();
    let page_receipt = controls.request_page(PageRequest {
        token: page,
        index: 0,
        size: NonZeroU64::new(1).unwrap(),
    });
    assert_eq!(settled(&page_receipt).await, IntentState::Committed);
    let before = source.snapshot();
    let before_key = before.row_key(TableIndex::ZERO);
    let filter = IntentToken::new(27).unwrap();
    let filter_receipt =
        controls.request_filter(filter, Some(Arc::new(|row| row.symbol.as_ref() == "A1")));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    let after = source.snapshot();
    assert_eq!(after.row_key(TableIndex::ZERO), before_key);
    assert_eq!(after.revisions().ordering, before.revisions().ordering + 1);
    assert_eq!(after.revisions().universe, before.revisions().universe + 1);
    assert_eq!(after.demand_generation(), before.demand_generation() + 1);
    assert_eq!(
        after.committed_state().page.as_ref().unwrap().total_pages,
        Some(1)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filter_can_reorder_without_changing_pre_page_membership() {
    let source = two_row_source_on(async_runtime());
    let reverse = Arc::new(AtomicBool::new(false));
    let comparator_reverse = Arc::clone(&reverse);
    source
        .register_comparator(
            Col::A,
            Arc::new(move |left, right| {
                let order = left.symbol.cmp(&right.symbol);
                if comparator_reverse.load(Ordering::Acquire) {
                    order.reverse()
                } else {
                    order
                }
            }),
        )
        .unwrap();
    let sort = IntentToken::new(28).unwrap();
    let sort_receipt =
        source.request_sort(SortRequest::single(Col::A, SortDirection::Ascending, sort));
    assert_eq!(settled(&sort_receipt).await, IntentState::Committed);
    let before = source.snapshot();
    reverse.store(true, Ordering::Release);
    let filter = IntentToken::new(29).unwrap();
    let filter_receipt = source
        .controls()
        .request_filter(filter, Some(Arc::new(|_| true)));
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    let after = source.snapshot();
    assert_eq!(after.revisions().ordering, before.revisions().ordering + 1);
    assert_eq!(after.revisions().universe, before.revisions().universe);
    assert_eq!(
        after.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(2))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_page_requests_and_clears_are_snapshot_noops() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let initial = source.snapshot();
    let clear = IntentToken::new(40).unwrap();
    assert_eq!(controls.clear_page(clear), IntentReceipt::committed(clear));
    assert!(Arc::ptr_eq(&initial, &source.snapshot()));

    let first = IntentToken::new(41).unwrap();
    let first_receipt = controls.request_page(PageRequest {
        token: first,
        index: 0,
        size: NonZeroU64::new(1).unwrap(),
    });
    assert_eq!(settled(&first_receipt).await, IntentState::Committed);
    let paged = source.snapshot();
    let repeat = IntentToken::new(42).unwrap();
    assert_eq!(
        controls.request_page(PageRequest {
            token: repeat,
            index: 0,
            size: NonZeroU64::new(1).unwrap(),
        }),
        IntentReceipt::committed(repeat)
    );
    assert!(Arc::ptr_eq(&paged, &source.snapshot()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sort_admitted_while_a_replace_computes_commits_against_the_new_rows() {
    let source = two_row_source_on(async_runtime());
    source
        .register_comparator(
            Col::A,
            Arc::new(|left: &Row, right: &Row| left.symbol.cmp(&right.symbol)),
        )
        .unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let blocked = Arc::new(AtomicBool::new(false));
    let rendezvous = Arc::new(std::sync::Barrier::new(2));
    let (filter_armed, filter_blocked, filter_rendezvous) = (
        Arc::clone(&armed),
        Arc::clone(&blocked),
        Arc::clone(&rendezvous),
    );
    let filter_receipt = source.controls().request_filter(
        IntentToken::new(43).unwrap(),
        Some(Arc::new(move |_: &Row| {
            if filter_armed.load(Ordering::Acquire) && !filter_blocked.swap(true, Ordering::AcqRel)
            {
                filter_rendezvous.wait();
                filter_rendezvous.wait();
            }
            true
        })),
    );
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    armed.store(true, Ordering::Release);
    // The worker computes this replace under the committed filter and
    // blocks inside it.
    let replace = source.replace(
        row_token(),
        vec![(RowKey(1), row("B2")), (RowKey(2), row("A2"))],
    );
    rendezvous.wait();
    let sort = IntentToken::new(44).unwrap();
    let sort_receipt =
        source.request_sort(SortRequest::single(Col::A, SortDirection::Ascending, sort));
    rendezvous.wait();
    assert_eq!(settled(&replace).await, IntentState::Committed);
    assert_eq!(settled(&sort_receipt).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(
        snapshot.committed_state().sort.direction_for(&Col::A),
        Some(SortDirection::Ascending)
    );
    // Sorted over the new rows: "A2" (key 2) before "B2" (key 1).
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(2))
    );
    assert_eq!(
        snapshot.row_for_key(&RowKey(1)).unwrap().symbol.as_ref(),
        "B2"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacement_filter_can_reenter_source_mutation_without_deadlock() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let armed = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    let nested = Arc::new(std::sync::Mutex::new(None));
    let callback_source = source.clone();
    let callback_armed = Arc::clone(&armed);
    let callback_entered = Arc::clone(&entered);
    let callback_nested = Arc::clone(&nested);
    let filter = IntentToken::new(45).unwrap();
    let filter_receipt = controls.request_filter(
        filter,
        Some(Arc::new(move |_| {
            if callback_armed.load(Ordering::Acquire)
                && !callback_entered.swap(true, Ordering::AcqRel)
            {
                *callback_nested.lock().unwrap() =
                    Some(callback_source.replace(row_token(), vec![(RowKey(9), row("nested"))]));
            }
            true
        })),
    );
    assert_eq!(settled(&filter_receipt).await, IntentState::Committed);
    armed.store(true, Ordering::Release);

    let outer = source.replace(
        row_token(),
        vec![(RowKey(1), row("A2")), (RowKey(2), row("B2"))],
    );
    let state = tokio::time::timeout(Duration::from_millis(500), settled(&outer))
        .await
        .expect("a replace whose filter re-enters the source must not deadlock");
    assert_eq!(state, IntentState::Committed);
    assert!(entered.load(Ordering::Acquire));
    let nested = nested
        .lock()
        .unwrap()
        .take()
        .expect("the filter admitted a nested replace");
    // The nested replace was admitted after the outer one was captured, so
    // it commits after it.
    assert_eq!(settled(&nested).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(9))
    );

    let clear = IntentToken::new(46).unwrap();
    let clear_receipt = controls.request_filter(clear, None);
    assert_eq!(settled(&clear_receipt).await, IntentState::Committed);
}

fn paused_two_row_source() -> InMemoryTableDataSource<Row, RowKey, Col> {
    InMemoryTableDataSource::new_with_paused_worker(
        async_runtime(),
        vec![(RowKey(1), row("A")), (RowKey(2), row("B"))],
    )
    .unwrap()
}

fn pending_state(receipt: &IntentReceipt) -> IntentState {
    receipt.completion().expect("accepted").state()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_page_noop_supersedes_a_different_pending_page_intent() {
    let source = paused_two_row_source();
    let controls = source.controls();
    let initial = source.snapshot();
    let pending = IntentToken::new(49).unwrap();
    let pending_receipt = controls.request_page(PageRequest {
        token: pending,
        index: 1,
        size: NonZeroU64::new(1).unwrap(),
    });
    assert_eq!(pending_state(&pending_receipt), IntentState::Pending);
    let clear = IntentToken::new(50).unwrap();
    assert_eq!(controls.clear_page(clear), IntentReceipt::committed(clear));
    assert_eq!(
        pending_state(&pending_receipt),
        IntentState::Superseded { by: clear }
    );
    assert_eq!(source.pending_intent_count(), 0);
    source.resume_worker_dequeue();
    assert!(Arc::ptr_eq(&initial, &source.snapshot()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn equal_committed_page_supersedes_a_pending_clear() {
    let source = paused_two_row_source();
    let controls = source.controls();
    let page = IntentToken::new(51).unwrap();
    let page_receipt = controls.request_page(PageRequest {
        token: page,
        index: 0,
        size: NonZeroU64::new(1).unwrap(),
    });
    // The worker is paused: commit the page on this thread.
    source.drain_worker_inline();
    assert_eq!(pending_state(&page_receipt), IntentState::Committed);
    let paged = source.snapshot();
    assert_eq!(paged.row_count(), TableIndex::new(1));

    let pending_clear = IntentToken::new(52).unwrap();
    let clear_receipt = controls.clear_page(pending_clear);
    assert_eq!(pending_state(&clear_receipt), IntentState::Pending);
    let same_page = IntentToken::new(53).unwrap();
    assert_eq!(
        controls.request_page(PageRequest {
            token: same_page,
            index: 0,
            size: NonZeroU64::new(1).unwrap(),
        }),
        IntentReceipt::committed(same_page)
    );
    assert_eq!(
        pending_state(&clear_receipt),
        IntentState::Superseded { by: same_page }
    );
    source.resume_worker_dequeue();
    assert!(Arc::ptr_eq(&paged, &source.snapshot()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_pending_intent_token_is_rejected_without_replacing_the_pending_intent() {
    let source = paused_two_row_source();
    let controls = source.controls();
    let token = IntentToken::new(54).unwrap();
    let receipt = controls.request_filter(token, Some(Arc::new(|_| false)));
    assert_eq!(pending_state(&receipt), IntentState::Pending);
    assert!(matches!(
        controls.request_filter(token, Some(Arc::new(|_| true))),
        IntentReceipt::Rejected {
            token: rejected,
            error: TableDataError {
                kind: TableErrorKind::InvalidSource,
                ..
            }
        } if rejected == token
    ));
    assert_eq!(pending_state(&receipt), IntentState::Pending);
    source.resume_worker_dequeue();
    assert_eq!(settled(&receipt).await, IntentState::Committed);
    assert_eq!(source.snapshot().row_count(), TableIndex::ZERO);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn superseded_filter_never_publishes_and_newest_commits() {
    let source = paused_two_row_source();
    let controls = source.controls();
    let older = IntentToken::new(20).unwrap();
    let newer = IntentToken::new(21).unwrap();
    let older_receipt = controls.request_filter(older, Some(Arc::new(|_| false)));
    let newer_receipt = controls.request_filter(newer, Some(Arc::new(|_| true)));
    assert_eq!(
        pending_state(&older_receipt),
        IntentState::Superseded { by: newer }
    );
    source.resume_worker_dequeue();
    assert_eq!(settled(&newer_receipt).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.row_count(), TableIndex::new(2));
    assert_eq!(snapshot.committed_state().filter_revision, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_intents_keep_one_pending_and_compute_only_the_newest() {
    let source = paused_two_row_source();
    let controls = source.controls();
    let calls: Arc<Vec<AtomicUsize>> = Arc::new((0..32).map(|_| AtomicUsize::new(0)).collect());
    let mut receipts = Vec::new();
    for index in 0..32_usize {
        let token = IntentToken::new(100 + u64::try_from(index).unwrap()).unwrap();
        let counter = Arc::clone(&calls);
        let keep_all = index != 31;
        let receipt = controls.request_filter(
            token,
            Some(Arc::new(move |_| {
                counter[index].fetch_add(1, Ordering::Relaxed);
                keep_all
            })),
        );
        assert!(
            matches!(receipt, IntentReceipt::Accepted { token: accepted, .. } if accepted == token)
        );
        receipts.push(receipt);
    }
    assert_eq!(source.pending_intent_count(), 1);
    for (index, receipt) in receipts.iter().enumerate().take(31) {
        let by = IntentToken::new(101 + u64::try_from(index).unwrap()).unwrap();
        assert_eq!(pending_state(receipt), IntentState::Superseded { by });
    }
    source.resume_worker_dequeue();
    assert_eq!(settled(&receipts[31]).await, IntentState::Committed);
    assert_eq!(source.pending_intent_count(), 0);
    assert!(
        calls[..31]
            .iter()
            .all(|count| count.load(Ordering::Relaxed) == 0)
    );
    assert!(calls[31].load(Ordering::Relaxed) > 0);
    assert_eq!(source.snapshot().row_count(), TableIndex::ZERO);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_filter_applies_to_rows_replaced_while_it_computes() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let entered = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let blocked = Arc::new(AtomicBool::new(false));
    let (filter_entered, filter_release, filter_blocked) = (
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&blocked),
    );
    let token = IntentToken::new(23).unwrap();
    let receipt = controls.request_filter(
        token,
        Some(Arc::new(move |row: &Row| {
            if !filter_blocked.swap(true, Ordering::AcqRel) {
                filter_entered.wait();
                filter_release.wait();
            }
            row.symbol.as_ref() != "B"
        })),
    );
    entered.wait();
    // The worker is inside the filter's job. The replace waits for it, then
    // computes under the filter that job commits.
    let replace = source.replace(
        row_token(),
        vec![(RowKey(3), row("C")), (RowKey(4), row("B"))],
    );
    release.wait();
    assert_eq!(settled(&receipt).await, IntentState::Committed);
    assert_eq!(settled(&replace).await, IntentState::Committed);
    let after = source.snapshot();
    assert_eq!(after.row_count(), TableIndex::new(1));
    assert_eq!(
        after.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(3))
    );
    assert_eq!(after.committed_state().filter_revision, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn many_committed_intents_leave_no_pending_state() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    for value in 1_000_u64..1_300 {
        let token = IntentToken::new(value).unwrap();
        let receipt = controls.request_filter(token, Some(Arc::new(|_| true)));
        assert_eq!(settled(&receipt).await, IntentState::Committed);
    }
    assert_eq!(source.pending_intent_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_settled_before_the_wait_starts_is_observed() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let receipt = controls.request_filter(IntentToken::new(22).unwrap(), Some(Arc::new(|_| true)));
    let completion = receipt.completion().expect("accepted").clone();
    while !completion.is_settled() {
        tokio::task::yield_now().await;
    }
    let state = tokio::time::timeout(std::time::Duration::from_millis(250), completion.settled())
        .await
        .expect("a settled completion must not wait");
    assert_eq!(state, IntentState::Committed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filter_then_sort_compose_into_one_desired_query() {
    let source = paused_two_row_source();
    source
        .register_comparator(
            Col::A,
            Arc::new(|left, right| left.symbol.cmp(&right.symbol)),
        )
        .unwrap();
    let filter = source.controls().request_filter(
        IntentToken::new(60).unwrap(),
        Some(Arc::new(|row| row.symbol.as_ref() == "A")),
    );
    let sort_token = IntentToken::new(61).unwrap();
    let sort = source.request_sort(SortRequest::single(
        Col::A,
        SortDirection::Descending,
        sort_token,
    ));
    assert_eq!(
        pending_state(&filter),
        IntentState::Superseded { by: sort_token }
    );
    source.resume_worker_dequeue();
    assert_eq!(settled(&sort).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.committed_state().filter_revision, 1);
    assert_eq!(snapshot.committed_state().sort[0].column, Col::A);
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(1))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_comparator_intent_leaves_the_desired_query_unchanged() {
    let source = paused_two_row_source();
    let filter = source.controls().request_filter(
        IntentToken::new(62).unwrap(),
        Some(Arc::new(|row| row.symbol.as_ref() == "A")),
    );
    let rejected = IntentToken::new(63).unwrap();
    assert!(matches!(
        source.request_sort(SortRequest::single(Col::Missing, SortDirection::Ascending, rejected)),
        IntentReceipt::Rejected {
            token,
            error: TableDataError { kind: TableErrorKind::InvalidSource, .. }
        } if token == rejected
    ));
    assert_eq!(pending_state(&filter), IntentState::Pending);
    source.resume_worker_dequeue();
    assert_eq!(settled(&filter).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert!(snapshot.committed_state().sort.is_empty());
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn newer_intent_while_a_job_runs_recomputes_and_never_rejects() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let entered = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let blocked = Arc::new(AtomicBool::new(false));
    let (filter_entered, filter_release, filter_blocked) = (
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&blocked),
    );
    let first = controls.request_filter(
        IntentToken::new(64).unwrap(),
        Some(Arc::new(move |_| {
            if !filter_blocked.swap(true, Ordering::AcqRel) {
                filter_entered.wait();
                filter_release.wait();
            }
            true
        })),
    );
    entered.wait();
    let newer = IntentToken::new(65).unwrap();
    let second = controls.request_filter(newer, Some(Arc::new(|row| row.symbol.as_ref() == "B")));
    assert_eq!(pending_state(&first), IntentState::Superseded { by: newer });
    release.wait();
    assert_eq!(settled(&second).await, IntentState::Committed);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
    assert_eq!(
        snapshot.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(2))
    );
    assert_eq!(snapshot.committed_state().filter_revision, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn obsolete_queued_sort_never_calls_its_comparator() {
    let source = paused_two_row_source();
    let a_calls = Arc::new(AtomicUsize::new(0));
    let b_calls = Arc::new(AtomicUsize::new(0));
    let (a_counter, b_counter) = (Arc::clone(&a_calls), Arc::clone(&b_calls));
    source
        .register_comparator(
            Col::A,
            Arc::new(move |left, right| {
                a_counter.fetch_add(1, Ordering::Relaxed);
                left.symbol.cmp(&right.symbol)
            }),
        )
        .unwrap();
    source
        .register_comparator(
            Col::B,
            Arc::new(move |left, right| {
                b_counter.fetch_add(1, Ordering::Relaxed);
                right.symbol.cmp(&left.symbol)
            }),
        )
        .unwrap();
    let _obsolete = source.request_sort(SortRequest::single(
        Col::A,
        SortDirection::Ascending,
        IntentToken::new(66).unwrap(),
    ));
    let newest = source.request_sort(SortRequest::single(
        Col::B,
        SortDirection::Ascending,
        IntentToken::new(67).unwrap(),
    ));
    source.resume_worker_dequeue();
    assert_eq!(settled(&newest).await, IntentState::Committed);
    assert_eq!(a_calls.load(Ordering::Relaxed), 0);
    assert!(b_calls.load(Ordering::Relaxed) > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_keeps_a_pending_job_valid() {
    let source = two_row_source_on(async_runtime());
    let controls = source.controls();
    let initial_generation = source.snapshot().demand_generation();
    let entered = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let blocked = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let (filter_entered, filter_release, filter_blocked, filter_calls) = (
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&blocked),
        Arc::clone(&calls),
    );
    let receipt = controls.request_filter(
        IntentToken::new(68).unwrap(),
        Some(Arc::new(move |row: &Row| {
            filter_calls.fetch_add(1, Ordering::Relaxed);
            if !filter_blocked.swap(true, Ordering::AcqRel) {
                filter_entered.wait();
                filter_release.wait();
            }
            row.symbol.as_ref() == "A"
        })),
    );
    entered.wait();
    let refresh = IntentToken::new(69).unwrap();
    assert_eq!(source.refresh(refresh), IntentReceipt::committed(refresh));
    release.wait();
    assert_eq!(settled(&receipt).await, IntentState::Committed);
    // One pass over the two rows: the job that ran across the refresh
    // committed, with no recompute.
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    let snapshot = source.snapshot();
    assert_eq!(snapshot.demand_generation(), initial_generation + 2);
    assert_eq!(snapshot.row_count(), TableIndex::new(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panicking_comparator_rejects_its_intent_and_keeps_the_committed_query() {
    let source = two_row_source_on(async_runtime());
    source
        .register_comparator(
            Col::B,
            Arc::new(|_, _| panic!("comparator failure (expected by this test)")),
        )
        .unwrap();
    source
        .register_comparator(
            Col::A,
            Arc::new(|left, right| left.symbol.cmp(&right.symbol)),
        )
        .unwrap();
    let failing = source.request_sort(SortRequest::single(
        Col::B,
        SortDirection::Ascending,
        IntentToken::new(70).unwrap(),
    ));
    assert!(matches!(
        settled(&failing).await,
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
    assert!(source.snapshot().committed_state().sort.is_empty());
    let recovered = source.request_sort(SortRequest::single(
        Col::A,
        SortDirection::Descending,
        IntentToken::new(71).unwrap(),
    ));
    assert_eq!(settled(&recovered).await, IntentState::Committed);
    assert_eq!(source.snapshot().committed_state().sort[0].column, Col::A);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_last_in_memory_owner_cancels_workers_without_task_leak() {
    let probe;
    {
        let source = two_row_source_on(async_runtime());
        let controls = source.controls();
        probe = source.worker_probe();
        controls.request_filter(IntentToken::new(30).unwrap(), Some(Arc::new(|_| true)));
        assert!(probe.in_flight_task_count() > 0);
        drop(controls);
        drop(source);
    }
    probe.wait_until_in_flight(0).await;
    assert_eq!(probe.in_flight_task_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_source_with_paused_dequeue_does_not_keep_inner_alive() {
    let probe;
    let completion;
    {
        let source = InMemoryTableDataSource::<Row, RowKey, Col>::new_with_paused_worker(
            async_runtime(),
            vec![(RowKey(1), row("A"))],
        )
        .unwrap();
        probe = source.worker_probe();
        assert_eq!(probe.in_flight_task_count(), 1);
        let receipt = source
            .controls()
            .request_filter(IntentToken::new(31).unwrap(), Some(Arc::new(|_| false)));
        completion = receipt.completion().expect("accepted").clone();
        assert_eq!(completion.state(), IntentState::Pending);
        drop(source);
    }
    probe.wait_until_in_flight(0).await;
    assert_eq!(probe.in_flight_task_count(), 0);
    assert!(matches!(
        completion.settled().await,
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_stopped_by_shutdown_rejects_its_pending_intent_and_every_later_one() {
    let runtime = async_runtime();
    let source = InMemoryTableDataSource::<Row, RowKey, Col>::new_with_paused_worker(
        runtime.clone(),
        vec![(RowKey(1), row("A")), (RowKey(2), row("B"))],
    )
    .unwrap();
    let controls = source.controls();
    let receipt = controls.request_filter(IntentToken::new(72).unwrap(), Some(Arc::new(|_| false)));
    assert_eq!(pending_state(&receipt), IntentState::Pending);
    runtime.shutdown_token().cancel();
    let state = tokio::time::timeout(Duration::from_secs(5), settled(&receipt))
        .await
        .expect("a stopped worker settles the intent it left pending");
    assert!(matches!(
        state,
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
    assert_eq!(source.pending_intent_count(), 0);
    let later = controls.request_filter(IntentToken::new(73).unwrap(), Some(Arc::new(|_| false)));
    assert!(!later.is_accepted());
    // Row intents need the worker too: a closed worker rejects them at
    // admission, and the rows stay as committed.
    let replace = source.replace(
        row_token(),
        vec![
            (RowKey(1), row("A")),
            (RowKey(2), row("B")),
            (RowKey(3), row("C")),
        ],
    );
    assert!(matches!(
        replace,
        IntentReceipt::Rejected { error, .. } if error.kind == TableErrorKind::InvalidSource
    ));
    assert_eq!(source.snapshot().row_count(), TableIndex::new(2));
}

#[test]
fn a_runtime_that_drops_the_worker_rejects_its_pending_intent() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("test runtime builds");
    let source = two_row_source_on(RuntimeContext::new(runtime.handle().clone()));
    let receipt = source
        .controls()
        .request_filter(IntentToken::new(74).unwrap(), Some(Arc::new(|_| false)));
    assert_eq!(pending_state(&receipt), IntentState::Pending);
    // The worker task was never polled; shutting the runtime down drops it.
    drop(runtime);
    assert!(matches!(
        pending_state(&receipt),
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
    assert_eq!(source.pending_intent_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_returns_before_any_comparator_runs() {
    let source = paused_two_row_source();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    source
        .register_comparator(
            Col::A,
            Arc::new(move |left: &Row, right: &Row| {
                counted.fetch_add(1, Ordering::Relaxed);
                left.symbol.cmp(&right.symbol)
            }),
        )
        .unwrap();
    let sort = IntentToken::new(80).unwrap();
    let sort_receipt =
        source.request_sort(SortRequest::single(Col::A, SortDirection::Ascending, sort));
    source.drain_worker_inline();
    assert_eq!(pending_state(&sort_receipt), IntentState::Committed);
    calls.store(0, Ordering::Relaxed);
    let before = source.snapshot();

    let receipt = source.replace(
        row_token(),
        vec![
            (RowKey(3), row("C")),
            (RowKey(4), row("A")),
            (RowKey(5), row("B")),
        ],
    );
    assert_eq!(pending_state(&receipt), IntentState::Pending);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "a comparator ran on the caller's thread"
    );
    assert!(Arc::ptr_eq(&before, &source.snapshot()));
    assert_eq!(source.pending_intent_count(), 1);

    source.resume_worker_dequeue();
    assert_eq!(settled(&receipt).await, IntentState::Committed);
    assert!(calls.load(Ordering::Relaxed) > 0);
    assert_eq!(
        source.snapshot().row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(4))
    );
    assert_eq!(source.pending_intent_count(), 0);
}

#[test]
fn replace_computes_on_a_blocking_pool_thread() {
    let source = two_row_source();
    let threads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&threads);
    source
        .register_comparator(
            Col::A,
            Arc::new(move |left: &Row, right: &Row| {
                seen.lock().unwrap().push(std::thread::current().id());
                left.symbol.cmp(&right.symbol)
            }),
        )
        .unwrap();
    let sort = source.request_sort(SortRequest::single(
        Col::A,
        SortDirection::Ascending,
        IntentToken::new(81).unwrap(),
    ));
    assert_eq!(settle_blocking(&sort), IntentState::Committed);
    threads.lock().unwrap().clear();

    replace_and_wait(&source, vec![(RowKey(1), row("B")), (RowKey(2), row("A"))]);
    let caller = std::thread::current().id();
    let threads = threads.lock().unwrap();
    assert!(!threads.is_empty(), "the replace sorted its rows");
    assert!(
        threads.iter().all(|thread| *thread != caller),
        "a comparator ran on the caller's thread"
    );
}

/// A row value that records which thread dropped it.
#[derive(Debug)]
struct DropProbe {
    id: u64,
    drops: Arc<std::sync::Mutex<Vec<(u64, std::thread::ThreadId)>>>,
}

impl PartialEq for DropProbe {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.drops
            .lock()
            .unwrap()
            .push((self.id, std::thread::current().id()));
    }
}

#[test]
fn a_replaced_store_never_drops_on_the_thread_that_held_its_snapshot() {
    const ROWS: u64 = 64;
    let drops = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = |id| DropProbe {
        id,
        drops: Arc::clone(&drops),
    };
    let source = InMemoryTableDataSource::<DropProbe, RowKey, Col>::new(
        sync_runtime(),
        (0..ROWS).map(|key| (RowKey(key), probe(key))).collect(),
    )
    .unwrap();
    // This thread plays the table: it holds the snapshot it laid out until
    // its next layout, after the replace has committed.
    let held = source.snapshot();
    let replace = source.replace(
        row_token(),
        (0..ROWS)
            .map(|key| (RowKey(key), probe(ROWS + key)))
            .collect(),
    );
    assert_eq!(settle_blocking(&replace), IntentState::Committed);
    // The worker runs one job at a time, so once a later intent commits it
    // has returned from the replace's commit.
    let first = source.upsert(row_token(), [(RowKey(0), probe(2 * ROWS))]);
    assert_eq!(settle_blocking(&first), IntentState::Committed);
    drop(held);

    let caller = std::thread::current().id();
    let replaced_drops = |on_caller: bool| {
        drops
            .lock()
            .unwrap()
            .iter()
            .filter(|&&(id, thread)| id < ROWS && (!on_caller || thread == caller))
            .count()
    };
    assert_eq!(
        replaced_drops(true),
        0,
        "the replaced rows dropped with the snapshot this thread held"
    );
    // The next wake finds the replaced snapshot held by no one else.
    let second = source.upsert(row_token(), [(RowKey(1), probe(2 * ROWS + 1))]);
    assert_eq!(settle_blocking(&second), IntentState::Committed);
    eventually("the replaced rows to drop", || {
        replaced_drops(false) == usize::try_from(ROWS).unwrap()
    });
    assert_eq!(replaced_drops(true), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replace_supersedes_the_replace_admitted_before_it() {
    let source = paused_two_row_source();
    let first = source.replace(row_token(), vec![(RowKey(3), row("C"))]);
    let second_token = row_token();
    let second = source.replace(second_token, vec![(RowKey(4), row("D"))]);
    assert_eq!(
        pending_state(&first),
        IntentState::Superseded { by: second_token }
    );
    assert_eq!(source.pending_intent_count(), 1);
    source.resume_worker_dequeue();
    assert_eq!(settled(&second).await, IntentState::Committed);
    assert_eq!(
        source.snapshot().row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(4))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_comparator_rejects_the_replace_and_keeps_the_rows() {
    let source = two_row_source_on(async_runtime());
    source
        .register_comparator(
            Col::A,
            Arc::new(|left: &Row, right: &Row| {
                assert!(
                    left.symbol.as_ref() != "panic" && right.symbol.as_ref() != "panic",
                    "comparator panic"
                );
                left.symbol.cmp(&right.symbol)
            }),
        )
        .unwrap();
    let sort = source.request_sort(SortRequest::single(
        Col::A,
        SortDirection::Ascending,
        IntentToken::new(82).unwrap(),
    ));
    assert_eq!(settled(&sort).await, IntentState::Committed);
    let before = source.snapshot();

    let replace = source.replace(
        row_token(),
        vec![(RowKey(1), row("panic")), (RowKey(2), row("B"))],
    );
    assert!(matches!(
        settled(&replace).await,
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
    assert!(Arc::ptr_eq(&before, &source.snapshot()));
    // The worker survived the panic.
    let next = source.replace(
        row_token(),
        vec![(RowKey(1), row("Z")), (RowKey(2), row("B"))],
    );
    assert_eq!(settled(&next).await, IntentState::Committed);
    assert_eq!(
        source.snapshot().row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(2))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_stopped_by_shutdown_rejects_its_pending_row_intent() {
    let runtime = async_runtime();
    let source = InMemoryTableDataSource::<Row, RowKey, Col>::new_with_paused_worker(
        runtime.clone(),
        vec![(RowKey(1), row("A")), (RowKey(2), row("B"))],
    )
    .unwrap();
    let before = source.snapshot();
    let replace = source.replace(row_token(), vec![(RowKey(3), row("C"))]);
    assert_eq!(pending_state(&replace), IntentState::Pending);
    assert_eq!(source.pending_intent_count(), 1);
    runtime.shutdown_token().cancel();
    // The source is still alive, so only the stopped worker can settle it.
    let state = tokio::time::timeout(Duration::from_secs(5), settled(&replace))
        .await
        .expect("a stopped worker settles the row intent it left pending");
    assert!(matches!(
        state,
        IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
    ));
    assert_eq!(source.pending_intent_count(), 0);
    assert!(Arc::ptr_eq(&before, &source.snapshot()));
}
