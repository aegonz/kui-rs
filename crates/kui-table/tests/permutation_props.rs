#![cfg(feature = "test-introspection")]

//! Stable-key permutation properties at the source ownership boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::{Arc, LazyLock};

use kui::RuntimeContext;
use kui::composites::TableIndex;
use kui_table::{
    ColumnCapabilities, ColumnResizeBounds, ColumnWidth, InMemoryTableColumnSource,
    InMemoryTableDataSource, IntentReceipt, IntentState, IntentToken, PageRequest, ReorderRequest,
    ResizeRequest, SortDirection, SortRequest, TableColumnDescriptor, TableColumnSnapshot,
    TableColumnSource, TableDataSnapshot, TableDataSource, TableLoadState,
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
            IntentReceipt::committed(token)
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
        IntentReceipt::committed(token)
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

const QUOTE_KEYS: u64 = 2_000;

/// A row whose sort key ties often (`value`), made total by its own key, so
/// two sources with the same rows in any storage order display the same
/// order.
#[derive(Clone, Debug, PartialEq)]
struct Quote {
    key: u64,
    value: u64,
}

type Quotes = InMemoryTableDataSource<Quote, u64, u8>;

/// The next fixed-seed draw: the 64-bit LCG's high bits.
fn draw(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

/// A paused source of `rows` under the query `seed` picks: a sort
/// direction, a filter modulus, and a page or none.
fn quotes(rows: &BTreeMap<u64, Quote>, seed: u64) -> Quotes {
    let source = Quotes::new_with_paused_worker(
        RuntimeContext::new(RUNTIME.handle().clone()),
        rows.iter()
            .map(|(&key, quote)| (key, quote.clone()))
            .collect(),
    )
    .expect("unique keys");
    source
        .register_comparator(
            0,
            Arc::new(|left: &Quote, right: &Quote| {
                left.value.cmp(&right.value).then(left.key.cmp(&right.key))
            }),
        )
        .expect("one comparator");
    let direction = if seed.is_multiple_of(2) {
        SortDirection::Ascending
    } else {
        SortDirection::Descending
    };
    let modulus = 2 + seed % 5;
    let mut receipts = vec![source.request_sort(SortRequest::single(0, direction, fresh()))];
    source.drain_worker_inline();
    receipts.push(source.controls().request_filter(
        fresh(),
        Some(Arc::new(move |quote: &Quote| {
            !quote.value.is_multiple_of(modulus)
        })),
    ));
    source.drain_worker_inline();
    if seed.is_multiple_of(3) {
        receipts.push(source.controls().request_page(PageRequest {
            token: fresh(),
            index: 2,
            size: NonZeroU64::new(64).expect("nonzero"),
        }));
        source.drain_worker_inline();
    }
    for receipt in &receipts {
        assert_eq!(settled_now(receipt), IntentState::Committed);
    }
    source
}

fn fresh() -> IntentToken {
    IntentToken::fresh().expect("the token counter is not exhausted")
}

fn settled_now(receipt: &IntentReceipt) -> IntentState {
    receipt.completion().expect("accepted").state()
}

fn display_keys(source: &Quotes) -> Vec<u64> {
    let snapshot = source.snapshot();
    (0..snapshot.row_count().get())
        .map(|row| match snapshot.row_key(TableIndex::new(row)) {
            TableLoadState::Ready(key) => key,
            state => panic!("row {row} was not ready: {state:?}"),
        })
        .collect()
}

#[test]
fn patched_display_equals_recomputed_display() {
    for seed in 1..=6_u64 {
        let mut state = seed;
        let mut model: BTreeMap<u64, Quote> = (0..QUOTE_KEYS)
            .map(|key| {
                let value = draw(&mut state) % 10_000;
                (key, Quote { key, value })
            })
            .collect();
        let patched = quotes(&model, seed);
        let recomputed = quotes(&model, seed);
        for step in 0..256_u64 {
            let mut transaction = patched.transaction(fresh());
            for _ in 0..=draw(&mut state) % 6 {
                let key = draw(&mut state) % QUOTE_KEYS;
                if draw(&mut state).is_multiple_of(4) {
                    model.remove(&key);
                    transaction.remove(key);
                } else {
                    let quote = Quote {
                        key,
                        value: draw(&mut state) % 10_000,
                    };
                    model.insert(key, quote.clone());
                    transaction.upsert(key, quote);
                }
            }
            let patch = transaction.commit();
            patched.drain_worker_inline();
            let replace = recomputed.replace(
                fresh(),
                model
                    .iter()
                    .map(|(&key, quote)| (key, quote.clone()))
                    .collect(),
            );
            recomputed.drain_worker_inline();
            assert_eq!(
                settled_now(&patch),
                IntentState::Committed,
                "seed {seed} step {step}"
            );
            assert_eq!(
                settled_now(&replace),
                IntentState::Committed,
                "seed {seed} step {step}"
            );
            assert_eq!(
                display_keys(&patched),
                display_keys(&recomputed),
                "seed {seed} step {step}"
            );
            assert_eq!(
                patched.snapshot().committed_state(),
                recomputed.snapshot().committed_state(),
                "seed {seed} step {step}"
            );
        }
    }
}
