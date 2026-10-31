#![cfg(feature = "test-introspection")]

pub mod support;

use std::sync::{Arc, LazyLock, Mutex};

use kui::RuntimeContext;
use kui::composites::{AxisRange, TableIndex};
use kui::layout::Size;
use kui_table::{
    DataChangeKind, InMemoryTableDataSource, IntentState, IntentToken, SortDirection, SortRequest,
    TableChangeSet, TableDataSource,
};

use support::{SourceFixture, TableHarnessExt};

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("source update runtime must build")
});

#[test]
fn one_cell_publication_reconciles_only_that_realized_cell() {
    let fixture = SourceFixture::new(1_000_000, 1_000);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let before = h.table_diagnostics();
    fixture.publish_cell(TableIndex::new(2), TableIndex::new(1), "changed");
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(
        after.reconciled_body_cells - before.reconciled_body_cells,
        1
    );
    assert_eq!(after.full_window_resets, before.full_window_resets);
}

#[test]
fn source_publication_targets_table_element_not_factory() {
    let fixture = SourceFixture::new(100, 10);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let table_id = h.table_element_id();
    fixture.publish_cell(TableIndex::ZERO, TableIndex::ZERO, "new");
    assert!(h.is_layout_changed(table_id));
    assert!(h.is_paint_dirty(table_id));
    assert!(!h.is_rebuild_dirty(table_id));
}

#[derive(Clone, Copy, Debug)]
enum Query {
    Plain,
    SortedByValue,
    ValuesBelow(u64),
}

#[derive(Clone, Copy, Debug)]
enum Mutation {
    Upsert(u64, u64),
    Remove(u64),
    Replace(fn(u64) -> u64),
}

/// What one mutation of a ten-row in-memory source (key `k` holds `k * 10`)
/// publishes under `query`: its one change's kind, or `None`.
fn published_kind(query: Query, mutation: Mutation) -> Option<DataChangeKind<u8>> {
    let source = InMemoryTableDataSource::<u64, u64, u8>::new_with_paused_worker(
        RuntimeContext::new(RUNTIME.handle().clone()),
        (0..10).map(|key| (key, key * 10)).collect(),
    )
    .unwrap();
    source
        .register_comparator(0, Arc::new(|left: &u64, right: &u64| left.cmp(right)))
        .unwrap();
    let token = || IntentToken::fresh().unwrap();
    let setup = match query {
        Query::Plain => None,
        Query::SortedByValue => {
            Some(source.request_sort(SortRequest::single(0, SortDirection::Ascending, token())))
        }
        Query::ValuesBelow(bound) => Some(
            source
                .controls()
                .request_filter(token(), Some(Arc::new(move |value: &u64| *value < bound))),
        ),
    };
    source.drain_worker_inline();
    if let Some(receipt) = setup {
        assert_eq!(
            receipt.completion().unwrap().state(),
            IntentState::Committed
        );
    }
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&kinds);
    let _subscription = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            if let TableChangeSet::Data(change) = change {
                recorded.lock().unwrap().push(change.kind);
            }
        }))
        .unwrap()
        .subscription;
    let receipt = match mutation {
        Mutation::Upsert(key, value) => source.upsert(token(), [(key, value)]),
        Mutation::Remove(key) => source.remove(token(), [key]),
        Mutation::Replace(value) => {
            source.replace(token(), (0..10).map(|key| (key, value(key))).collect())
        }
    };
    // The worker is paused: the job commits, and the listener runs, here.
    source.drain_worker_inline();
    assert_eq!(
        receipt.completion().unwrap().state(),
        IntentState::Committed
    );
    let mut kinds = std::mem::take(&mut *kinds.lock().unwrap());
    assert!(kinds.len() <= 1, "one mutation publishes once: {kinds:?}");
    kinds.pop()
}

#[test]
fn in_memory_mutations_publish_the_narrowest_kind() {
    let rows = |start, end| {
        Some(DataChangeKind::Rows(
            std::iter::once(AxisRange::new(TableIndex::new(start), TableIndex::new(end)).unwrap())
                .collect(),
        ))
    };
    let cases = [
        (
            "value only",
            Query::Plain,
            Mutation::Upsert(3, 31),
            rows(3, 4),
        ),
        (
            "move",
            Query::SortedByValue,
            Mutation::Upsert(3, 95),
            Some(DataChangeKind::Ordering),
        ),
        (
            "insert",
            Query::Plain,
            Mutation::Upsert(10, 100),
            Some(DataChangeKind::Universe),
        ),
        (
            "remove",
            Query::Plain,
            Mutation::Remove(3),
            Some(DataChangeKind::Universe),
        ),
        (
            "filter in",
            Query::ValuesBelow(50),
            Mutation::Upsert(7, 5),
            Some(DataChangeKind::Universe),
        ),
        (
            "filter out",
            Query::ValuesBelow(50),
            Mutation::Upsert(3, 60),
            Some(DataChangeKind::Universe),
        ),
        (
            "replace with equal rows",
            Query::Plain,
            Mutation::Replace(|key| key * 10),
            None,
        ),
        (
            "replace with new values",
            Query::Plain,
            Mutation::Replace(|key| key * 10 + 1),
            rows(0, 10),
        ),
    ];
    for (name, query, mutation, expected) in cases {
        assert_eq!(published_kind(query, mutation), expected, "{name}");
    }
}

#[test]
fn one_cell_publication_does_not_scan_the_logical_dimensions() {
    let fixture = SourceFixture::new(1_000_000, 1_000_000);
    let mut h = fixture.harness(Size::new(400.0, 240.0));
    h.pump();
    let before = h.table_diagnostics();
    fixture.publish_cell(TableIndex::new(2), TableIndex::new(1), "changed");
    h.pump();
    let after = h.table_diagnostics();
    assert_eq!(
        after.source_descriptor_reads, before.source_descriptor_reads,
        "a cell publication must not read column descriptors"
    );
    assert_eq!(
        after.source_row_reads - before.source_row_reads,
        1,
        "a Cells publication reprojects only its one affected row key"
    );
    assert!(
        after.source_cell_reads - before.source_cell_reads <= before.realized_body_cells.max(1),
        "a targeted publication may revisit only the retained window"
    );
}
