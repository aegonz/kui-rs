#![cfg(feature = "test-introspection")]

//! Stable-key permutation properties at the source ownership boundary.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use kui::RuntimeContext;
use kui::composites::TableIndex;
use kui_table::{
    ColumnCapabilities, ColumnResizeBounds, ColumnWidth, InMemoryTableColumnSource, IntentReceipt,
    IntentToken, ReorderRequest, ResizeRequest, TableColumnDescriptor, TableColumnSnapshot,
    TableColumnSource, TableLoadState,
};

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("permutation runtime must build")
});

const COLUMNS: u64 = 8;

#[test]
fn deterministic_reorder_walks_preserve_one_bijection() {
    let first = columns();
    let second = columns();
    for step in 0..128_u64 {
        let column = step.wrapping_mul(5).wrapping_add(3) % COLUMNS;
        let mut before = step.wrapping_mul(3).wrapping_add(1) % COLUMNS;
        if before == column {
            before = (before + 1) % COLUMNS;
        }
        let before = (step % 5 != 0).then_some(before);
        apply_reorder(&first, step + 1, column, before);
        apply_reorder(&second, step + 1_000, column, before);

        let first_keys = ready_keys(&first);
        let second_keys = ready_keys(&second);
        assert_eq!(first_keys, second_keys);
        assert_eq!(
            first_keys.iter().copied().collect::<BTreeSet<_>>(),
            (0..COLUMNS).collect::<BTreeSet<_>>()
        );
        for (display_index, key) in first_keys.iter().copied().enumerate() {
            assert_eq!(
                first.snapshot().display_index_of(&key),
                Some(TableIndex::new(
                    u64::try_from(display_index).expect("eight columns fit u64"),
                ))
            );
        }
    }
}

#[test]
fn sparse_width_overrides_follow_keys_across_a_reverse_reorder() {
    let source = columns();
    let mut expected_widths = Vec::new();
    for key in 0..COLUMNS {
        let width = 41.0 + f64::from(u32::try_from(key).expect("eight columns fit u32")) * 13.0;
        expected_widths.push(width);
        let token = IntentToken::new(key + 1).expect("test token is valid");
        assert_eq!(
            source.request_resize(ResizeRequest {
                token,
                column: key,
                width,
            }),
            IntentReceipt::Accepted { token }
        );
    }

    for key in 1..COLUMNS {
        apply_reorder(&source, 100 + key, key, Some(key - 1));
    }
    assert_eq!(ready_keys(&source), (0..COLUMNS).rev().collect::<Vec<_>>());

    let snapshot = source.snapshot();
    let layout = snapshot
        .layout_for(640.0)
        .expect("committed source metrics must lay out");
    for (key, expected_width) in expected_widths.into_iter().enumerate() {
        let key = u64::try_from(key).expect("eight columns fit u64");
        let index = snapshot
            .display_index_of(&key)
            .expect("every stable key remains in the permutation");
        assert_eq!(
            layout
                .metrics
                .extent_at(index)
                .expect("permuted metric remains addressable"),
            expected_width
        );
    }
}

fn columns() -> InMemoryTableColumnSource<String, u64> {
    let descriptors = (0..COLUMNS)
        .map(|key| {
            TableColumnDescriptor::text(
                key,
                format!("Column {key}"),
                ColumnWidth::fixed(80.0).expect("test width is valid"),
                ColumnCapabilities {
                    sortable: true,
                    resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
                    reorderable: true,
                    row_header: false,
                },
            )
        })
        .collect();
    InMemoryTableColumnSource::new(RuntimeContext::new(RUNTIME.handle().clone()), descriptors)
        .expect("permutation descriptors are valid")
}

fn apply_reorder(
    source: &InMemoryTableColumnSource<String, u64>,
    token_value: u64,
    column: u64,
    before: Option<u64>,
) {
    let token = IntentToken::new(token_value).expect("test token is valid");
    assert_eq!(
        source.request_reorder(ReorderRequest {
            token,
            column,
            before,
        }),
        IntentReceipt::Accepted { token }
    );
}

fn ready_keys(source: &InMemoryTableColumnSource<String, u64>) -> Vec<u64> {
    let snapshot = source.snapshot();
    (0..COLUMNS)
        .map(|index| match snapshot.column_key(TableIndex::new(index)) {
            TableLoadState::Ready(key) => key,
            state => panic!("column {index} was not ready: {state:?}"),
        })
        .collect()
}
