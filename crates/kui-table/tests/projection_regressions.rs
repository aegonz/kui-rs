#![cfg(feature = "test-introspection")]

pub mod support;

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::composites::{AxisRange, TableIndex};
use kui::layout::Size;
use kui_table::testing::DeterministicIntentTokens;
use kui_table::{
    ChangedColumns, IntentReceipt, TableDataError, TableErrorKind, TableLoadState,
    TablePlaceholderKind, TableRetryHandle,
};
use kui_test::Harness;

use support::{SourceFixture, TableHarnessExt, TestColumnKey, TestRowKey};

#[test]
fn row_loading_and_stale_projections_become_ready_via_bounded_row_changes() {
    assert_row_projection_becomes_ready(TableLoadState::Loading, "loading");
    assert_row_projection_becomes_ready(
        TableLoadState::Stale(TestRowKey::new(0)),
        "stable source key is stale",
    );
}

fn assert_row_projection_becomes_ready(
    initial: TableLoadState<TestRowKey>,
    expected_placeholder: &'static str,
) {
    let fixture = SourceFixture::new(1_000_000, 1_000_000);
    fixture.set_row_state(TableIndex::ZERO, initial);
    let placeholders = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&placeholders);
    let mut h = fixture.configured_harness(Size::new(240.0, 120.0), move |table| {
        let recorded = Arc::clone(&recorded);
        table.placeholder_builder(move |context| {
            if context.display_row == TableIndex::ZERO && context.display_column == TableIndex::ZERO
            {
                let label = match context.kind {
                    TablePlaceholderKind::Loading => "loading".to_owned(),
                    TablePlaceholderKind::PermanentError { error }
                    | TablePlaceholderKind::RetryableError { error, .. } => {
                        error.message.to_string()
                    }
                    TablePlaceholderKind::Empty => "empty".to_owned(),
                };
                recorded
                    .lock()
                    .expect("placeholder observations poisoned")
                    .push(label);
            }
            Box::new(TextView::new("placeholder")) as Box<dyn AnyView>
        })
    });
    h.pump();
    assert!(
        placeholders
            .lock()
            .expect("placeholder observations poisoned")
            .iter()
            .any(|label| label == expected_placeholder),
        "the initial projected row state must render through the typed placeholder policy"
    );
    let before = h.table_diagnostics();

    fixture.publish_row_state(TableIndex::ZERO, TableLoadState::Ready(TestRowKey::new(0)));
    h.pump();

    assert_eq!(
        identity_at(&h, TableIndex::ZERO, TableIndex::ZERO),
        "(TestRowKey(0), TestColumnKey(0))",
        "DataChangeKind::Rows must evict and recapture only the affected row key"
    );
    let after = h.table_diagnostics();
    assert!(
        after.source_row_reads - before.source_row_reads <= before.realized_rows.max(1),
        "a one-row publication may revisit only the retained projection"
    );
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PlaceholderObservation {
    row: TableIndex,
    column: TableIndex,
    kind: TableErrorKind,
    message: String,
}

#[test]
fn duplicate_ready_row_and_column_keys_are_distinct_non_actionable_placeholders() {
    let fixture = SourceFixture::new(100, 100);
    fixture.set_row_state(
        TableIndex::new(1),
        TableLoadState::Ready(TestRowKey::new(0)),
    );
    fixture.set_column_key(
        TableIndex::new(1),
        TableLoadState::Ready(TestColumnKey::new(0)),
    );
    let observations = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&observations);
    let row_actions = Arc::new(AtomicU64::new(0));
    let cell_actions = Arc::new(AtomicU64::new(0));
    let counted_rows = Arc::clone(&row_actions);
    let counted_cells = Arc::clone(&cell_actions);
    let mut h = fixture.configured_harness(Size::new(240.0, 120.0), move |table| {
        let recorded = Arc::clone(&recorded);
        let counted_rows = Arc::clone(&counted_rows);
        let counted_cells = Arc::clone(&counted_cells);
        table
            .placeholder_builder(move |context| {
                if let TablePlaceholderKind::PermanentError { error } = context.kind {
                    recorded
                        .lock()
                        .expect("placeholder observations poisoned")
                        .push(PlaceholderObservation {
                            row: context.display_row,
                            column: context.display_column,
                            kind: error.kind.clone(),
                            message: error.message.to_string(),
                        });
                }
                Box::new(TextView::new("invalid source")) as Box<dyn AnyView>
            })
            .on_row_activate(move |_| {
                counted_rows.fetch_add(1, Ordering::Relaxed);
            })
            .on_cell_activate(move |_| {
                counted_cells.fetch_add(1, Ordering::Relaxed);
            })
    });
    h.pump();

    let duplicate_coordinates = [
        (TableIndex::new(1), TableIndex::ZERO),
        (TableIndex::ZERO, TableIndex::new(1)),
        (TableIndex::new(1), TableIndex::new(1)),
    ];
    let identities: Vec<_> = duplicate_coordinates
        .iter()
        .map(|&(row, column)| identity_at(&h, row, column))
        .collect();
    assert_ne!(identities[0], identities[1]);
    assert_ne!(identities[0], identities[2]);
    assert_ne!(identities[1], identities[2]);
    assert!(identities.iter().all(|identity| {
        identity.contains("PlaceholderIdentity") && identity.contains("DuplicateInvalidSource")
    }));

    let observed = observations
        .lock()
        .expect("placeholder observations poisoned");
    for &(row, column) in &duplicate_coordinates {
        assert!(observed.iter().any(|observation| {
            observation.row == row
                && observation.column == column
                && observation.kind == TableErrorKind::InvalidSource
                && observation.message == "duplicate stable key in retained Table projection"
        }));
    }
    drop(observed);

    h.click_at(40.0, 72.0);
    h.click_at(120.0, 44.0);
    h.click_at(120.0, 72.0);
    assert_eq!(row_actions.load(Ordering::Relaxed), 0);
    assert_eq!(cell_actions.load(Ordering::Relaxed), 0);
}

#[test]
fn placeholder_identity_tracks_structural_revisions_only() {
    let fixture = SourceFixture::new(1_000_000, 1_000_000);
    fixture.set_row_state(TableIndex::ZERO, TableLoadState::Loading);
    let mut h = fixture.harness(Size::new(240.0, 120.0));
    h.pump();
    let initial = identity_at(&h, TableIndex::ZERO, TableIndex::ZERO);

    fixture.publish_cell(TableIndex::new(2), TableIndex::new(2), "unrelated");
    h.pump();
    assert_eq!(
        identity_at(&h, TableIndex::ZERO, TableIndex::ZERO),
        initial,
        "content-only changes must retain placeholder identity"
    );

    fixture.publish_column_content(TableIndex::new(2));
    h.pump();
    assert_eq!(
        identity_at(&h, TableIndex::ZERO, TableIndex::ZERO),
        initial,
        "unrelated column content must also retain placeholder identity"
    );

    fixture.publish_data_ordering();
    h.pump();
    let data_structural = identity_at(&h, TableIndex::ZERO, TableIndex::ZERO);
    assert_ne!(data_structural, initial);

    fixture.publish_column_schema();
    h.pump();
    let column_structural = identity_at(&h, TableIndex::ZERO, TableIndex::ZERO);
    assert_ne!(column_structural, data_structural);
}

#[test]
fn retryable_row_key_error_uses_exact_generation_row_column_and_fresh_tokens() {
    let fixture = SourceFixture::new(100, 100);
    let row = TableIndex::new(2);
    let column = TableIndex::new(3);
    fixture.set_row_state(
        row,
        TableLoadState::Error(TableDataError::retryable("row key unavailable")),
    );
    fixture.set_demand_generation(73);
    let retries = Arc::new(Mutex::new(Vec::<TableRetryHandle>::new()));
    let captured = Arc::clone(&retries);
    let tokens = DeterministicIntentTokens::starting_at(
        NonZeroU64::new(41).expect("fixture token is nonzero"),
    );
    let mut h = fixture.configured_harness(Size::new(400.0, 160.0), move |table| {
        let captured = Arc::clone(&captured);
        table
            .with_intent_tokens(tokens.clone())
            .placeholder_builder(move |context| {
                if context.display_row == row
                    && context.display_column == column
                    && let TablePlaceholderKind::RetryableError { retry, .. } = context.kind
                {
                    captured.lock().expect("retry handles poisoned").push(retry);
                }
                Box::new(TextView::new("retry")) as Box<dyn AnyView>
            })
    });
    h.pump();
    assert_eq!(fixture.last_demand().data_generation(), 73);
    let retry = retries
        .lock()
        .expect("retry handles poisoned")
        .last()
        .cloned()
        .expect("retryable projected row error must expose a retry handle");

    assert_eq!(
        retry.retry().expect("first retry must issue a token"),
        IntentReceipt::Accepted {
            token: kui_table::IntentToken::new(41).expect("fixture token is valid")
        }
    );
    assert_eq!(
        retry
            .retry()
            .expect("second retry must issue a fresh token"),
        IntentReceipt::Accepted {
            token: kui_table::IntentToken::new(42).expect("fixture token is valid")
        }
    );

    let requests = fixture.retry_requests();
    assert_eq!(requests.len(), 2);
    for (request, token) in requests.iter().zip([41, 42]) {
        assert_eq!(request.token.get(), token);
        assert_eq!(request.data_generation, 73);
        assert_eq!(
            request.rows.as_slice(),
            [AxisRange::new(
                row,
                row.checked_add(1).expect("fixture row has a successor"),
            )
            .expect("one-row range is valid")]
        );
        assert_eq!(
            request.columns,
            ChangedColumns::Keys(smallvec::smallvec![TestColumnKey::new(3)])
        );
    }
}

fn identity_at(harness: &Harness, row: TableIndex, column: TableIndex) -> String {
    harness
        .realized_grid_cells_by_identity()
        .into_iter()
        .find_map(|(identity, cell)| (cell.row == row && cell.col == column).then_some(identity))
        .unwrap_or_else(|| panic!("expected realized cell at ({row:?}, {column:?})"))
}
