#![cfg(feature = "test-introspection")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use kui::RuntimeContext;
use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::composites::{AxisExtents, AxisPosition, AxisRange, CellRange};
use kui_table::*;
use smallvec::smallvec;

static TEST_RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("source-contract runtime must build")
});

fn test_runtime() -> RuntimeContext {
    RuntimeContext::new(TEST_RUNTIME.handle().clone())
}

fn assert_data_object_safe<T, R, C>(source: Arc<dyn TableDataSource<T, R, C>>)
where
    T: Send + Sync + 'static,
    R: TableKey,
    C: TableKey,
{
    let binding = source
        .subscribe_and_snapshot(Arc::new(|_| {}))
        .expect("object-safe data source must bind");
    let _ = binding.snapshot.row_count();
    drop(binding.subscription);
}

fn assert_columns_object_safe<T, C>(source: Arc<dyn TableColumnSource<T, C>>)
where
    T: Send + Sync + 'static,
    C: TableKey,
{
    let binding = source
        .subscribe_and_snapshot(Arc::new(|_| {}))
        .expect("object-safe column source must bind");
    let _ = binding.snapshot.column_count();
    drop(binding.subscription);
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RowKey(u64);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum ColumnKey {
    Symbol,
    Quantity,
}

struct ExternalSnapshot {
    value: String,
    committed: CommittedDataState<ColumnKey>,
}

impl TableDataSnapshot<String, RowKey, ColumnKey> for ExternalSnapshot {
    fn revisions(&self) -> DataRevisions {
        DataRevisions::default()
    }

    fn demand_generation(&self) -> u64 {
        0
    }

    fn row_count(&self) -> TableIndex {
        TableIndex::new(1)
    }

    fn row_key(&self, row: TableIndex) -> TableLoadState<RowKey> {
        if row == TableIndex::ZERO {
            TableLoadState::Ready(RowKey(1))
        } else {
            TableLoadState::Empty
        }
    }

    fn cell(
        &self,
        row: TableIndex,
        _display_column: TableIndex,
        _column: &ColumnKey,
    ) -> TableLoadState<&String> {
        if row == TableIndex::ZERO {
            TableLoadState::Ready(&self.value)
        } else {
            TableLoadState::Empty
        }
    }

    fn committed_state(&self) -> &CommittedDataState<ColumnKey> {
        &self.committed
    }
}

struct ExternalSource {
    snapshot: Arc<ExternalSnapshot>,
    receiver: std::sync::Mutex<Option<TableDemandReceiver<ColumnKey>>>,
}

struct ExternalColumnSnapshot {
    descriptor: Arc<TableColumnDescriptor<String, ColumnKey>>,
    metrics: kui::composites::AxisExtentSnapshot,
}

impl TableColumnSnapshot<String, ColumnKey> for ExternalColumnSnapshot {
    fn revisions(&self) -> ColumnRevisions {
        ColumnRevisions::default()
    }

    fn column_count(&self) -> TableIndex {
        TableIndex::new(1)
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<ColumnKey> {
        if column == TableIndex::ZERO {
            TableLoadState::Ready(self.descriptor.key().clone())
        } else {
            TableLoadState::Empty
        }
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<String, ColumnKey>>> {
        if column == TableIndex::ZERO {
            TableLoadState::Ready(Arc::clone(&self.descriptor))
        } else {
            TableLoadState::Empty
        }
    }

    fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
        self.metrics.clone()
    }

    fn layout_summary(&self) -> ColumnLayoutSummary {
        ColumnLayoutSummary {
            fixed_and_min_total: 80.0,
            flex_weight_total: 0.0,
            block_summaries: Arc::from([ColumnLayoutBlockSummary {
                range: AxisRange::from_u64(0, 1).unwrap(),
                fixed_and_min_total: 80.0,
                flex_weight_total: 0.0,
            }]),
        }
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
        Ok(ColumnLayoutSnapshot {
            revisions: ColumnRevisions::default(),
            constraint_width,
            metrics: self.metrics.clone(),
            total_estimate: 80.0,
        })
    }

    fn layout_for_resize_preview(
        &self,
        _constraint_width: f64,
        _column: &ColumnKey,
        _observed_index: TableIndex,
        _width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "external test columns are immutable",
        ))
    }

    fn display_index_of(&self, key: &ColumnKey) -> Option<TableIndex> {
        (key == self.descriptor.key()).then_some(TableIndex::ZERO)
    }
}

struct ExternalColumnSource {
    snapshot: Arc<ExternalColumnSnapshot>,
}

impl ExternalColumnSource {
    fn new() -> Self {
        Self {
            snapshot: Arc::new(ExternalColumnSnapshot {
                descriptor: Arc::new(TableColumnDescriptor::text(
                    ColumnKey::Symbol,
                    "Symbol",
                    ColumnWidth::fixed(80.0).unwrap(),
                    ColumnCapabilities::default(),
                )),
                metrics: AxisExtents::uniform(TableIndex::new(1), 80.0)
                    .unwrap()
                    .snapshot(),
            }),
        }
    }
}

impl TableColumnSource<String, ColumnKey> for ExternalColumnSource {
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<String, ColumnKey>> {
        self.snapshot.clone()
    }

    fn subscribe_and_snapshot(
        &self,
        _listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableColumnBinding<String, ColumnKey>, TableDataError> {
        let snapshot: Arc<dyn TableColumnSnapshot<String, ColumnKey>> = self.snapshot.clone();
        Ok(TableSourceBinding::new(
            snapshot,
            TableSubscription::empty(),
        ))
    }

    fn request_resize(&self, request: ResizeRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("external test source is immutable"),
        }
    }

    fn request_reorder(&self, request: ReorderRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("external test source is immutable"),
        }
    }

    fn try_submit_measurements(
        &self,
        _measurements: ColumnMeasurementBatch<ColumnKey>,
    ) -> Result<(), TableDataError> {
        Err(TableDataError::invalid("external test source is immutable"))
    }
}

impl ExternalSource {
    fn new() -> Self {
        Self {
            snapshot: Arc::new(ExternalSnapshot {
                value: "external".to_owned(),
                committed: CommittedDataState::default(),
            }),
            receiver: std::sync::Mutex::new(None),
        }
    }
}

impl TableDataSource<String, RowKey, ColumnKey> for ExternalSource {
    fn snapshot(&self) -> Arc<dyn TableDataSnapshot<String, RowKey, ColumnKey>> {
        self.snapshot.clone()
    }

    fn subscribe_and_snapshot(
        &self,
        _listener: TableChangeListener<TableChangeSet<ColumnKey>>,
    ) -> Result<TableDataBinding<String, RowKey, ColumnKey>, TableDataError> {
        let snapshot: Arc<dyn TableDataSnapshot<String, RowKey, ColumnKey>> = self.snapshot.clone();
        Ok(TableSourceBinding::new(
            snapshot,
            TableSubscription::empty(),
        ))
    }

    fn open_demand(&self) -> TableDemandLease<ColumnKey> {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Unbounded);
        *self.receiver.lock().unwrap() = Some(receiver);
        lease
    }

    fn request_sort(&self, request: SortRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::committed(request.token)
    }

    fn refresh(&self, token: IntentToken) -> IntentReceipt {
        IntentReceipt::committed(token)
    }

    fn retry(&self, request: TableRetryRequest<ColumnKey>) -> IntentReceipt {
        IntentReceipt::committed(request.token)
    }
}

#[test]
fn third_party_source_can_construct_atomic_bindings_and_demand_channel() {
    let source = Arc::new(ExternalSource::new());
    let erased: Arc<dyn TableDataSource<String, RowKey, ColumnKey>> = source.clone();
    let binding = erased
        .subscribe_and_snapshot(Arc::new(|_| panic!("immutable external source emitted")))
        .unwrap();
    assert_eq!(binding.snapshot.row_count(), TableIndex::new(1));
    let _subscription = binding.subscription;
    let lease = erased.open_demand();
    let cells = CellRange {
        rows: AxisRange::from_u64(0, 1).unwrap(),
        columns: AxisRange::from_u64(0, 1).unwrap(),
    };
    lease
        .publish(
            TableViewportDemand::new(
                1,
                0,
                TableDemandWindow::new(DemandPriority::Visible, smallvec![cells]).unwrap(),
                TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells]).unwrap(),
                TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells]).unwrap(),
                Arc::from([(TableIndex::ZERO, ColumnKey::Symbol)]),
            )
            .unwrap(),
        )
        .unwrap();
    let receiver = source.receiver.lock().unwrap();
    let receiver = receiver.as_ref().unwrap();
    assert_eq!(receiver.latest().unwrap().epoch(), 1);
    lease.release();
    assert!(receiver.is_released());

    let external_columns: Arc<dyn TableColumnSource<String, ColumnKey>> =
        Arc::new(ExternalColumnSource::new());
    assert_columns_object_safe(external_columns.clone());
    assert_eq!(
        external_columns.snapshot().column_count(),
        TableIndex::new(1)
    );
}

#[test]
fn snapshots_are_immutable_after_new_revision_publishes() {
    let source = InMemoryTableDataSource::<String, RowKey>::new(
        test_runtime(),
        vec![(RowKey(1), "A".to_owned()), (RowKey(2), "B".to_owned())],
    )
    .unwrap();
    let old = source.snapshot();
    let receipt = source.replace(
        IntentToken::new(1).unwrap(),
        vec![(RowKey(3), "C".to_owned())],
    );
    let completion = receipt.completion().expect("the replace is accepted");
    assert_eq!(
        TEST_RUNTIME.block_on(completion.settled()),
        IntentState::Committed
    );
    let new = source.snapshot();
    assert_eq!(old.row_count(), TableIndex::new(2));
    assert_eq!(
        old.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(1))
    );
    assert_eq!(new.row_count(), TableIndex::new(1));
    assert_eq!(
        new.row_key(TableIndex::ZERO),
        TableLoadState::Ready(RowKey(3))
    );
    assert!(new.revisions().content > old.revisions().content);
}

#[test]
fn data_and_column_traits_are_object_safe() {
    let rows: Arc<dyn TableDataSource<String, RowKey, ColumnKey>> = Arc::new(
        InMemoryTableDataSource::new(test_runtime(), vec![(RowKey(1), "A".to_owned())]).unwrap(),
    );
    let columns: Arc<dyn TableColumnSource<String, ColumnKey>> = Arc::new(
        InMemoryTableColumnSource::new(
            test_runtime(),
            vec![TableColumnDescriptor::text(
                ColumnKey::Symbol,
                "Symbol",
                ColumnWidth::fixed(120.0).unwrap(),
                ColumnCapabilities::default(),
            )],
        )
        .unwrap(),
    );
    assert_data_object_safe(rows);
    assert_columns_object_safe(columns);
}

#[test]
fn source_lookup_supports_u64_logical_indices_without_allocation() {
    let source = SyntheticTableDataSource::<u64, u64, ColumnKey>::new(
        TableIndex::new(1_000_000_000),
        0,
        |row| row.get(),
    );
    let snapshot = source.snapshot();
    assert_eq!(
        snapshot.row_key(TableIndex::new(999_999_999)),
        TableLoadState::Ready(999_999_999)
    );
    assert_eq!(snapshot.storage_units(), 1);
}

#[test]
fn opaque_width_constructors_reject_invalid_geometry() {
    assert_eq!(
        IntentToken::new(0).unwrap_err().kind,
        TableErrorKind::InvalidSource
    );
    assert!(ColumnWidth::fixed(0.0).is_err());
    assert!(ColumnWidth::fixed(f64::NAN).is_err());
    assert!(ColumnWidth::flex(0.0, 10.0).is_err());
    assert!(ColumnWidth::flex(1.0, -1.0).is_err());
    assert!(ColumnWidth::intrinsic(20.0, 10.0).is_err());
    assert!(ColumnWidth::intrinsic(0.0, f64::INFINITY).is_err());
    assert_eq!(
        ColumnWidth::fixed(42.0).unwrap(),
        ColumnWidth::fixed(42.0).unwrap()
    );
}

#[test]
fn custom_descriptor_builders_and_accessible_projection_survive_width_copy() {
    let descriptor: TableColumnDescriptor<String, ColumnKey> = TableColumnDescriptor::custom(
        ColumnKey::Quantity,
        "Quantity",
        ColumnWidth::fixed(80.0).unwrap(),
        ColumnCapabilities {
            sortable: true,
            resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
            reorderable: true,
            row_header: false,
        },
        Arc::new(|_| Box::new(TextView::new("Qty")) as Box<dyn AnyView>),
        Arc::new(|ctx| Box::new(TextView::new(ctx.input.clone())) as Box<dyn AnyView>),
        Arc::new(|value: &String| Arc::<str>::from(value.as_str())),
    );
    let resized = descriptor.with_width(ColumnWidth::fixed(100.0).unwrap());
    assert_eq!(resized.key(), &ColumnKey::Quantity);
    assert_eq!(resized.accessible_label(), "Quantity");
    assert_eq!(resized.width(), ColumnWidth::fixed(100.0).unwrap());
    assert!(resized.capabilities().sortable);
    assert_eq!(
        resized.cell_accessible_value(&"17".to_owned()).as_ref(),
        "17"
    );
}

#[test]
fn demand_lease_is_latest_value_and_rejects_publish_after_release() {
    let source = InMemoryTableDataSource::<String, RowKey, ColumnKey>::new(
        test_runtime(),
        vec![(RowKey(1), "A".to_owned())],
    )
    .unwrap();
    let lease = source.open_demand();
    let cells = CellRange {
        rows: AxisRange::from_u64(0, 1).unwrap(),
        columns: AxisRange::from_u64(0, 1).unwrap(),
    };
    for epoch in [1, 2] {
        lease
            .publish(
                TableViewportDemand::new(
                    epoch,
                    source.snapshot().demand_generation(),
                    TableDemandWindow::new(DemandPriority::Visible, smallvec![cells]).unwrap(),
                    TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells]).unwrap(),
                    TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells]).unwrap(),
                    Arc::from([(TableIndex::ZERO, ColumnKey::Symbol)]),
                )
                .unwrap(),
            )
            .unwrap();
    }
    assert_eq!(source.latest_demand().unwrap().epoch(), 2);
    lease.release();
    let error = lease
        .publish(
            TableViewportDemand::new(
                3,
                0,
                TableDemandWindow::new(DemandPriority::Visible, smallvec![cells]).unwrap(),
                TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells]).unwrap(),
                TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells]).unwrap(),
                Arc::from([]),
            )
            .unwrap(),
        )
        .unwrap_err();
    assert_eq!(error.kind, TableErrorKind::InvalidSource);
}

#[test]
fn synthetic_columns_keep_constant_storage_at_u64_scale() {
    let source = SyntheticTableColumnSource::new(
        TableIndex::new(1_000_000_000),
        ColumnWidth::fixed(100.0).unwrap(),
        |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                format!("C{}", index.get()),
                ColumnWidth::fixed(100.0).unwrap(),
                ColumnCapabilities::default(),
            )
        },
    )
    .unwrap();
    assert_eq!(source.snapshot().storage_units(), 1);
    assert_eq!(
        source.snapshot().metrics().count(),
        TableIndex::new(1_000_000_000)
    );
    assert_eq!(
        source.snapshot().layout_summary().fixed_and_min_total,
        100_000_000_000.0
    );
    assert_eq!(
        source.snapshot().column_key(TableIndex::new(999_999_999)),
        TableLoadState::Ready(999_999_999)
    );
    let layout = source.snapshot().layout_for(1.0).unwrap();
    assert_eq!(layout.total_estimate, 100_000_000_000.0);
    assert_eq!(layout.metrics.count(), TableIndex::new(1_000_000_000));
}

#[test]
fn synthetic_columns_reject_intrinsic_widths_before_the_source_can_be_observed() {
    let error = match SyntheticTableColumnSource::new(
        TableIndex::new(1_000_000_000),
        ColumnWidth::intrinsic(40.0, 300.0).unwrap(),
        |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                "column",
                ColumnWidth::fixed(100.0).unwrap(),
                ColumnCapabilities::default(),
            )
        },
    ) {
        Ok(_) => panic!("an immutable synthetic source cannot publish intrinsic measurements"),
        Err(error) => error,
    };

    assert_eq!(error.kind, TableErrorKind::InvalidSource);
    assert!(error.message.contains("intrinsic"));
}

#[test]
fn immutable_synthetic_columns_do_not_advertise_or_preview_resize() {
    let count = TableIndex::new(1_000_000_000);
    let source =
        SyntheticTableColumnSource::new(count, ColumnWidth::fixed(100.0).unwrap(), |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                "column",
                ColumnWidth::fixed(100.0).unwrap(),
                ColumnCapabilities::default(),
            )
        })
        .unwrap();
    let snapshot = source.snapshot();
    let deep = TableIndex::new(999_999_999);
    let committed = snapshot.layout_for(800.0).unwrap();
    let descriptor = match snapshot.descriptor(deep) {
        TableLoadState::Ready(descriptor) => descriptor,
        state => panic!("synthetic descriptor must be ready, got {state:?}"),
    };
    assert!(descriptor.capabilities().resize_bounds.is_none());
    assert!(
        committed
            .metrics
            .same_state(&snapshot.layout_for(800.0).unwrap().metrics)
    );
    assert!(matches!(
        snapshot.layout_for_resize_preview(committed.constraint_width, &deep.get(), deep, 225.0),
        Err(TableDataError {
            kind: TableErrorKind::StaleIntent,
            ..
        })
    ));
}

#[test]
fn synthetic_uniform_flex_layout_is_constant_storage_and_constraint_aware() {
    let count = TableIndex::new(1_000_000_000);
    let source =
        SyntheticTableColumnSource::new(count, ColumnWidth::flex(2.0, 1.0).unwrap(), |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                "column",
                ColumnWidth::fixed(999.0).unwrap(),
                ColumnCapabilities::default(),
            )
        })
        .unwrap();
    let layout = source.snapshot().layout_for(3_000_000_000.0).unwrap();
    let cached = source.snapshot().layout_for(3_000_000_000.0).unwrap();
    assert_eq!(source.snapshot().storage_units(), 1);
    assert_eq!(layout.metrics.count(), count);
    assert_eq!(
        layout
            .metrics
            .extent_at(TableIndex::new(999_999_999))
            .unwrap(),
        3.0
    );
    assert_eq!(layout.total_estimate, 3_000_000_000.0);
    assert!(layout.metrics.same_state(&cached.metrics));
    let descriptor = match source.snapshot().descriptor(TableIndex::ZERO) {
        TableLoadState::Ready(descriptor) => descriptor,
        other => panic!("expected ready descriptor, got {other:?}"),
    };
    assert_eq!(
        source.snapshot().column_key(TableIndex::ZERO),
        TableLoadState::Ready(*descriptor.key())
    );
    assert_eq!(descriptor.width(), ColumnWidth::flex(2.0, 1.0).unwrap());
    assert!(descriptor.capabilities().resize_bounds.is_none());
    assert!(!descriptor.capabilities().reorderable);
    let saturated = source.snapshot().layout_for(f64::MAX).unwrap();
    let represented_maximum = f64::from(f32::MAX);
    assert_eq!(
        saturated
            .metrics
            .extent_at(TableIndex::new(999_999_999))
            .unwrap(),
        represented_maximum
    );
    assert_eq!(
        saturated.total_estimate,
        represented_maximum * 1_000_000_000.0
    );
}

#[test]
fn synthetic_tiny_fixed_width_uses_representable_extent_everywhere() {
    let source = SyntheticTableColumnSource::new(
        TableIndex::new(2),
        ColumnWidth::fixed(f64::MIN_POSITIVE).unwrap(),
        |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                "tiny",
                ColumnWidth::fixed(1.0).unwrap(),
                ColumnCapabilities {
                    resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
                    reorderable: true,
                    ..ColumnCapabilities::default()
                },
            )
        },
    )
    .unwrap();
    let represented = f64::from(f32::MIN_POSITIVE);
    assert_eq!(
        source.snapshot().layout_summary().fixed_and_min_total,
        represented * 2.0
    );
    let layout = source.snapshot().layout_for(0.0).unwrap();
    assert_eq!(
        layout.metrics.extent_at(TableIndex::ZERO).unwrap(),
        represented
    );
    assert_eq!(layout.total_estimate, represented * 2.0);
    let descriptor = match source.snapshot().descriptor(TableIndex::ZERO) {
        TableLoadState::Ready(descriptor) => descriptor,
        other => panic!("expected ready descriptor, got {other:?}"),
    };
    assert!(descriptor.capabilities().resize_bounds.is_none());
    assert!(!descriptor.capabilities().reorderable);
}

#[test]
fn synthetic_huge_fixed_width_uses_representable_extent_everywhere() {
    let source = SyntheticTableColumnSource::new(
        TableIndex::new(2),
        ColumnWidth::fixed(f64::MAX).unwrap(),
        |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                "huge",
                ColumnWidth::fixed(f64::MAX).unwrap(),
                ColumnCapabilities::default(),
            )
        },
    )
    .unwrap();
    let represented = f64::from(f32::MAX);
    assert_eq!(
        source.snapshot().layout_summary().fixed_and_min_total,
        represented * 2.0
    );
    let layout = source.snapshot().layout_for(0.0).unwrap();
    assert_eq!(
        layout.metrics.extent_at(TableIndex::ZERO).unwrap(),
        represented
    );
    assert_eq!(layout.total_estimate, represented * 2.0);
}

#[test]
fn concurrent_same_constraint_synthetic_layout_shares_one_metric_state() {
    let source = SyntheticTableColumnSource::new(
        TableIndex::new(1_000),
        ColumnWidth::flex(1.0, 0.0).unwrap(),
        |index| {
            TableColumnDescriptor::<u64, u64>::text(
                index.get(),
                "column",
                ColumnWidth::flex(1.0, 0.0).unwrap(),
                ColumnCapabilities::default(),
            )
        },
    )
    .unwrap();
    let start = Arc::new(std::sync::Barrier::new(9));
    let handles = (0..8)
        .map(|_| {
            let source = source.clone();
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                source.snapshot().layout_for(10_000.0).unwrap().metrics
            })
        })
        .collect::<Vec<_>>();
    start.wait();
    let metrics = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Vec<_>>();
    assert!(
        metrics[1..]
            .iter()
            .all(|candidate| metrics[0].same_state(candidate))
    );
}

#[test]
fn concurrent_same_constraint_in_memory_layout_shares_one_metric_state() {
    let source = InMemoryTableColumnSource::new(
        test_runtime(),
        (0_u64..1_000)
            .map(|key| {
                TableColumnDescriptor::<u64, u64>::text(
                    key,
                    "column",
                    ColumnWidth::flex((key % 3 + 1) as f64, (key % 7) as f64).unwrap(),
                    ColumnCapabilities::default(),
                )
            })
            .collect(),
    )
    .unwrap();
    let snapshot = source.snapshot();
    let start = Arc::new(std::sync::Barrier::new(9));
    let handles = (0..8)
        .map(|_| {
            let snapshot = Arc::clone(&snapshot);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                snapshot.layout_for(10_000.0).unwrap().metrics
            })
        })
        .collect::<Vec<_>>();
    start.wait();
    let metrics = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect::<Vec<_>>();
    assert!(
        metrics[1..]
            .iter()
            .all(|candidate| metrics[0].same_state(candidate))
    );
}

#[test]
fn zero_minimum_policies_at_zero_constraint_keep_legal_storage_extents() {
    let source = InMemoryTableColumnSource::new(
        test_runtime(),
        vec![
            TableColumnDescriptor::<u64, u64>::text(
                0,
                "flex",
                ColumnWidth::flex(1.0, 0.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                1,
                "intrinsic",
                ColumnWidth::intrinsic(0.0, 100.0).unwrap(),
                ColumnCapabilities::default(),
            ),
        ],
    )
    .unwrap();
    let layout = source.snapshot().layout_for(0.0).unwrap();
    let represented_total = layout.metrics.estimated_total().unwrap();
    assert!(represented_total > 0.0);
    assert_eq!(layout.total_estimate, represented_total);
    let first = layout.metrics.extent_at(TableIndex::ZERO).unwrap();
    let second = layout.metrics.extent_at(TableIndex::new(1)).unwrap();
    assert!(first > 0.0);
    assert!(second > 0.0);
    assert_eq!(represented_total, first + second);
    assert_eq!(
        layout
            .metrics
            .relative_offset(AxisPosition::START, TableIndex::new(2))
            .unwrap(),
        represented_total
    );
    assert_eq!(
        layout
            .metrics
            .relative_offset(
                AxisPosition::new(TableIndex::new(1), 0.0).unwrap(),
                TableIndex::new(2),
            )
            .unwrap(),
        second
    );
}

fn naive_waterfill(constraint: f64) -> Vec<f64> {
    let epsilon = f64::from(f32::MIN_POSITIVE);
    let non_flex = 7.0 + epsilon;
    let flex = [(1.0, epsilon), (2.0, 5.0), (3.0, 20.0)];
    let mut widths = vec![7.0, 0.0, 0.0, epsilon, 0.0];
    let mut remaining = (constraint - non_flex).max(0.0);
    let mut active = vec![0_usize, 1, 2];
    loop {
        if active.is_empty() {
            break;
        }
        let total_weight: f64 = active.iter().map(|&index| flex[index].0).sum();
        let mut floored = false;
        for candidate in active.clone() {
            let (weight, floor) = flex[candidate];
            if remaining * weight / total_weight <= floor {
                widths[[1, 2, 4][candidate]] = floor;
                remaining = (remaining - floor).max(0.0);
                active.retain(|&index| index != candidate);
                floored = true;
            }
        }
        if !floored {
            for &candidate in &active {
                widths[[1, 2, 4][candidate]] = remaining * flex[candidate].0 / total_weight;
            }
            break;
        }
    }
    widths
}

#[test]
fn heterogeneous_layout_matches_naive_waterfill_for_cells_ranges_and_total() {
    let source = InMemoryTableColumnSource::new(
        test_runtime(),
        vec![
            TableColumnDescriptor::<u64, u64>::text(
                0,
                "fixed",
                ColumnWidth::fixed(7.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                1,
                "flex-zero",
                ColumnWidth::flex(1.0, 0.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                2,
                "flex-five",
                ColumnWidth::flex(2.0, 5.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                3,
                "intrinsic-zero",
                ColumnWidth::intrinsic(0.0, 50.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                4,
                "flex-twenty",
                ColumnWidth::flex(3.0, 20.0).unwrap(),
                ColumnCapabilities::default(),
            ),
        ],
    )
    .unwrap();
    for constraint in [0.0, 20.0, 40.0, 100.0, 1_000.0] {
        let expected = naive_waterfill(constraint);
        let layout = source.snapshot().layout_for(constraint).unwrap();
        for (index, expected) in expected.iter().copied().enumerate() {
            let actual = layout
                .metrics
                .extent_at(TableIndex::new(index as u64))
                .unwrap();
            assert!(
                (actual - expected).abs() <= 1e-9,
                "constraint={constraint} index={index}: {actual} != {expected}"
            );
        }
        let expected_total: f64 = expected.iter().sum();
        assert!((layout.total_estimate - expected_total).abs() <= 1e-9);
        assert!((layout.metrics.estimated_total().unwrap() - expected_total).abs() <= 1e-9);
        for (start, end) in [(0_usize, 2_usize), (1, 4), (2, 5)] {
            let actual = layout
                .metrics
                .relative_offset(
                    AxisPosition::new(TableIndex::new(start as u64), 0.0).unwrap(),
                    TableIndex::new(end as u64),
                )
                .unwrap();
            let expected_range: f64 = expected[start..end].iter().sum();
            assert!((actual - expected_range).abs() <= 1e-9);
        }
    }
}

#[test]
fn huge_width_policies_are_canonicalized_to_renderable_geometry() {
    let source = InMemoryTableColumnSource::new(
        test_runtime(),
        vec![
            TableColumnDescriptor::<u64, u64>::text(
                0,
                "fixed",
                ColumnWidth::fixed(f64::MAX).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                1,
                "intrinsic",
                ColumnWidth::intrinsic(f64::MAX, f64::MAX).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                2,
                "flex",
                ColumnWidth::flex(1.0, f64::MAX).unwrap(),
                ColumnCapabilities::default(),
            ),
        ],
    )
    .unwrap();
    let layout = source.snapshot().layout_for(0.0).unwrap();
    let represented = f64::from(f32::MAX);
    for index in 0_u64..3 {
        assert_eq!(
            layout.metrics.extent_at(TableIndex::new(index)).unwrap(),
            represented
        );
    }
    assert_eq!(layout.total_estimate, represented * 3.0);
    assert_eq!(layout.metrics.estimated_total().unwrap(), represented * 3.0);
}

#[test]
fn flex_waterfill_redistributes_after_heavy_column_hits_renderable_ceiling() {
    let source = InMemoryTableColumnSource::new(
        test_runtime(),
        vec![
            TableColumnDescriptor::<u64, u64>::text(
                0,
                "light",
                ColumnWidth::flex(1.0, 0.0).unwrap(),
                ColumnCapabilities::default(),
            ),
            TableColumnDescriptor::<u64, u64>::text(
                1,
                "heavy",
                ColumnWidth::flex(2.0, 0.0).unwrap(),
                ColumnCapabilities::default(),
            ),
        ],
    )
    .unwrap();
    let maximum = f64::from(f32::MAX);
    let layout = source.snapshot().layout_for(maximum * 1.75).unwrap();
    assert_eq!(
        layout.metrics.extent_at(TableIndex::ZERO).unwrap(),
        maximum * 0.75
    );
    assert_eq!(
        layout.metrics.extent_at(TableIndex::new(1)).unwrap(),
        maximum
    );
    assert_eq!(layout.total_estimate, maximum * 1.75);
}

#[test]
fn extreme_flex_weights_are_canonicalized_before_distribution() {
    for weights in [
        [f64::MIN_POSITIVE, f64::from(f32::MIN_POSITIVE)],
        [f64::MAX, f64::from(f32::MAX)],
    ] {
        let source = InMemoryTableColumnSource::new(
            test_runtime(),
            weights
                .into_iter()
                .enumerate()
                .map(|(index, weight)| {
                    TableColumnDescriptor::<u64, u64>::text(
                        index as u64,
                        "flex",
                        ColumnWidth::flex(weight, 0.0).unwrap(),
                        ColumnCapabilities::default(),
                    )
                })
                .collect(),
        )
        .unwrap();
        let layout = source.snapshot().layout_for(20.0).unwrap();
        assert_eq!(layout.metrics.extent_at(TableIndex::ZERO).unwrap(), 10.0);
        assert_eq!(layout.metrics.extent_at(TableIndex::new(1)).unwrap(), 10.0);
        assert_eq!(layout.total_estimate, 20.0);
    }
}

#[test]
fn uncached_layout_uses_bounded_aggregate_work_and_same_constraint_reuses_cache() {
    let descriptors = (0_u64..10_000)
        .map(|key| {
            TableColumnDescriptor::<u64, u64>::text(
                key,
                key.to_string(),
                ColumnWidth::flex((key % 3 + 1) as f64, (key % 11) as f64).unwrap(),
                ColumnCapabilities::default(),
            )
        })
        .collect();
    let source = InMemoryTableColumnSource::new(test_runtime(), descriptors).unwrap();
    let snapshot = source.snapshot();
    assert!(!snapshot.layout_summary().block_summaries.is_empty());
    snapshot.reset_layout_resolution_work();
    let first = snapshot.layout_for(250_000.0).unwrap();
    let first_work = snapshot.layout_resolution_work();
    assert!(first_work <= 256, "aggregate work was {first_work}");
    assert!(first.metrics.extent_at(TableIndex::new(9_999)).unwrap() > 0.0);
    let second = snapshot.layout_for(250_000.0).unwrap();
    assert_eq!(second.total_estimate, first.total_estimate);
    assert_eq!(snapshot.layout_resolution_work(), first_work);
}

fn patterned_class(
    width: ColumnWidth,
    label: &'static str,
    descriptor_projections: &Arc<AtomicUsize>,
) -> PatternedTableColumnClass<u64, u64> {
    let descriptor_projections = Arc::clone(descriptor_projections);
    PatternedTableColumnClass::new(
        width,
        |index| index.get(),
        move |_index, key| {
            descriptor_projections.fetch_add(1, Ordering::Relaxed);
            TableColumnDescriptor::text(*key, label, width, ColumnCapabilities::default())
        },
    )
}

fn patterned_source(
    count: TableIndex,
    widths: &[ColumnWidth],
    descriptor_projections: &Arc<AtomicUsize>,
) -> PatternedTableColumnSource<u64, u64> {
    let labels = ["fixed", "flex", "intrinsic-a", "intrinsic-b"];
    PatternedTableColumnSource::new(
        test_runtime(),
        count,
        widths
            .iter()
            .copied()
            .enumerate()
            .map(|(index, width)| patterned_class(width, labels[index], descriptor_projections))
            .collect(),
    )
    .unwrap()
}

fn next_patterned_batch_target(source: &PatternedTableColumnSource<u64, u64>) -> u64 {
    source
        .processed_measurement_batches()
        .checked_add(1)
        .expect("test measurement batch count")
}

fn wait_for_patterned_batches(source: &PatternedTableColumnSource<u64, u64>, target: u64) {
    TEST_RUNTIME.block_on(source.wait_for_processed_measurement_batches(target));
}

fn patterned_measurement_batch(
    source: &PatternedTableColumnSource<u64, u64>,
    measurements: impl Into<Arc<[ColumnMeasurement<u64>]>>,
) -> ColumnMeasurementBatch<u64> {
    ColumnMeasurementBatch::new(
        ColumnMeasurementOrigin::from_revisions(source.snapshot().revisions()),
        measurements,
    )
}

#[test]
fn patterned_column_source_billion_count_has_pattern_bounded_storage() {
    let widths = [
        ColumnWidth::fixed(10.0).unwrap(),
        ColumnWidth::flex(2.0, 20.0).unwrap(),
        ColumnWidth::intrinsic(30.0, 100.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let billion = patterned_source(TableIndex::new(1_000_000_000), &widths, &projections);
    let billion_snapshot = billion.snapshot();

    assert_eq!(billion_snapshot.pattern_class_count(), widths.len());
    assert_eq!(billion_snapshot.intrinsic_class_count(), 1);
    assert_eq!(
        billion_snapshot.column_count(),
        TableIndex::new(1_000_000_000)
    );
    assert_eq!(billion_snapshot.descriptor_projection_count(), 0);
    assert_eq!(billion_snapshot.layout_summary().block_summaries.len(), 1);
    let _ = billion_snapshot.layout_for(800.0).unwrap();
    assert_eq!(billion_snapshot.descriptor_projection_count(), 0);

    let small_projections = Arc::new(AtomicUsize::new(0));
    let small = patterned_source(TableIndex::new(10), &widths, &small_projections);
    let _ = small.snapshot().layout_for(800.0).unwrap();
    assert_eq!(
        billion_snapshot.retained_pattern_storage_units(),
        small.snapshot().retained_pattern_storage_units(),
    );
    assert!(billion_snapshot.retained_pattern_storage_units() <= widths.len() * 8 + 8);

    let maximum_projections = Arc::new(AtomicUsize::new(0));
    let maximum = patterned_source(TableIndex::new(u64::MAX), &widths, &maximum_projections);
    let maximum_snapshot = maximum.snapshot();
    assert_eq!(maximum_snapshot.column_count(), TableIndex::new(u64::MAX));
    assert_eq!(
        maximum_snapshot.retained_pattern_storage_units(),
        billion_snapshot.retained_pattern_storage_units(),
    );
    let maximum_layout = maximum_snapshot.layout_for(800.0).unwrap();
    assert_eq!(
        maximum_layout
            .metrics
            .extent_at(TableIndex::new(u64::MAX - 1))
            .unwrap(),
        30.0,
    );
    assert_eq!(maximum_snapshot.descriptor_projection_count(), 0);
}

#[test]
fn patterned_column_source_rejects_empty_pattern() {
    let result = PatternedTableColumnSource::<u64, u64>::new(
        test_runtime(),
        TableIndex::new(u64::MAX),
        Vec::new(),
    );
    assert!(matches!(
        result,
        Err(TableDataError {
            kind: TableErrorKind::InvalidSource,
            ..
        })
    ));
}

#[test]
fn patterned_column_source_mixed_range_sums_are_exact_at_deep_indices() {
    let widths = [
        ColumnWidth::fixed(10.0).unwrap(),
        ColumnWidth::flex(2.0, 20.0).unwrap(),
        ColumnWidth::intrinsic(30.0, 100.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let source = patterned_source(TableIndex::new(1_000_000_000), &widths, &projections);
    let snapshot = source.snapshot();
    let flex_occurrences = 333_333_333.0;
    let constraint = snapshot.layout_summary().fixed_and_min_total + flex_occurrences * 20.0;
    let layout = snapshot.layout_for(constraint).unwrap();

    assert_eq!(layout.metrics.extent_at(TableIndex::ZERO).unwrap(), 10.0);
    assert_eq!(layout.metrics.extent_at(TableIndex::new(1)).unwrap(), 40.0);
    assert_eq!(layout.metrics.extent_at(TableIndex::new(2)).unwrap(), 30.0);
    assert_eq!(
        layout
            .metrics
            .extent_for_range(AxisRange::from_u64(0, 7).unwrap())
            .unwrap(),
        170.0,
    );
    let deep = AxisRange::from_u64(900_000_001, 900_000_006).unwrap();
    assert_eq!(layout.metrics.extent_for_range(deep).unwrap(), 150.0);
    assert!(
        layout.metrics.metric_nodes_visited_for_range(deep) <= snapshot.pattern_class_count() + 4
    );
    assert_eq!(snapshot.descriptor_projection_count(), 0);
}

#[test]
fn patterned_column_source_weighted_flex_waterfill_respects_class_minimums() {
    let widths = [
        ColumnWidth::fixed(10.0).unwrap(),
        ColumnWidth::flex(1.0, 50.0).unwrap(),
        ColumnWidth::flex(3.0, 10.0).unwrap(),
        ColumnWidth::intrinsic(20.0, 100.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let source = patterned_source(TableIndex::new(8), &widths, &projections);
    let layout = source.snapshot().layout_for(280.0).unwrap();

    assert_eq!(layout.metrics.extent_at(TableIndex::ZERO).unwrap(), 10.0);
    assert_eq!(layout.metrics.extent_at(TableIndex::new(1)).unwrap(), 50.0);
    assert_eq!(layout.metrics.extent_at(TableIndex::new(2)).unwrap(), 60.0);
    assert_eq!(layout.metrics.extent_at(TableIndex::new(3)).unwrap(), 20.0);
    assert_eq!(layout.total_estimate, 280.0);
    assert_eq!(
        layout
            .metrics
            .extent_for_range(AxisRange::from_u64(3, 7).unwrap())
            .unwrap(),
        140.0,
    );
}

#[test]
fn patterned_column_source_exact_ranges_survive_large_small_cycles_and_deep_advances() {
    let large = 2_f64.powi(53);
    let exact_cycle = large + 2.0;
    let widths = [
        ColumnWidth::fixed(large).unwrap(),
        ColumnWidth::fixed(1.0).unwrap(),
        ColumnWidth::fixed(1.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let source = patterned_source(TableIndex::new(1_000_000_002), &widths, &projections);
    let metrics = source.snapshot().layout_for(0.0).unwrap().metrics;

    assert_eq!(
        metrics
            .extent_for_range(AxisRange::from_u64(0, 3).unwrap())
            .unwrap(),
        exact_cycle,
    );
    assert_eq!(
        metrics
            .extent_for_range(AxisRange::from_u64(0, 6).unwrap())
            .unwrap(),
        exact_cycle * 2.0,
    );
    assert_eq!(
        metrics
            .extent_for_range(AxisRange::from_u64(1, 3).unwrap())
            .unwrap(),
        2.0,
    );
    let lossy_left = metrics
        .extent_for_range(AxisRange::from_u64(0, 2).unwrap())
        .unwrap();
    let lossy_right = metrics
        .extent_for_range(AxisRange::from_u64(2, 3).unwrap())
        .unwrap();
    assert_ne!(
        lossy_left + lossy_right,
        exact_cycle,
        "consumers must not reconstruct a canonical range by reassociating rounded partitions",
    );

    assert_eq!(
        metrics.advance(AxisPosition::START, large).unwrap(),
        AxisPosition::new(TableIndex::new(1), 0.0).unwrap(),
    );
    assert_eq!(
        metrics
            .advance(AxisPosition::new(TableIndex::new(1), 0.0).unwrap(), 2.0)
            .unwrap(),
        AxisPosition::new(TableIndex::new(3), 0.0).unwrap(),
    );

    let deep = TableIndex::new(900_000_000);
    let deep_anchor = AxisPosition::new(deep, 0.0).unwrap();
    let after_large = metrics.advance(deep_anchor, large).unwrap();
    assert_eq!(
        after_large,
        AxisPosition::new(deep.checked_add(1).unwrap(), 0.0).unwrap()
    );
    assert_eq!(metrics.advance(after_large, -large).unwrap(), deep_anchor);

    for rotated in [
        [
            ColumnWidth::fixed(1.0).unwrap(),
            ColumnWidth::fixed(large).unwrap(),
            ColumnWidth::fixed(1.0).unwrap(),
        ],
        [
            ColumnWidth::fixed(1.0).unwrap(),
            ColumnWidth::fixed(1.0).unwrap(),
            ColumnWidth::fixed(large).unwrap(),
        ],
    ] {
        let rotated_source = patterned_source(TableIndex::new(6), &rotated, &projections);
        let rotated_metrics = rotated_source.snapshot().layout_for(0.0).unwrap().metrics;
        assert_eq!(
            rotated_metrics
                .extent_for_range(AxisRange::from_u64(0, 3).unwrap())
                .unwrap(),
            exact_cycle,
        );
    }
}

#[test]
fn patterned_column_source_extreme_flex_slope_survives_ceiling_and_permutation() {
    let maximum = f64::from(f32::MAX);
    let half = f64::from(f32::MAX / 2.0);
    let constraint = maximum * 1.5;
    let projections = Arc::new(AtomicUsize::new(0));

    for (widths, expected) in [
        (
            [
                ColumnWidth::flex(maximum, 0.0).unwrap(),
                ColumnWidth::flex(1.0, 0.0).unwrap(),
            ],
            [maximum, half],
        ),
        (
            [
                ColumnWidth::flex(1.0, 0.0).unwrap(),
                ColumnWidth::flex(maximum, 0.0).unwrap(),
            ],
            [half, maximum],
        ),
    ] {
        let source = patterned_source(TableIndex::new(2), &widths, &projections);
        let layout = source.snapshot().layout_for(constraint).unwrap();
        assert_eq!(
            layout.metrics.extent_at(TableIndex::ZERO).unwrap(),
            expected[0]
        );
        assert_eq!(
            layout.metrics.extent_at(TableIndex::new(1)).unwrap(),
            expected[1]
        );
        assert_eq!(layout.total_estimate, maximum + half);
    }

    for widths in [
        [
            ColumnWidth::flex(2.0, 20.0).unwrap(),
            ColumnWidth::flex(4.0, 40.0).unwrap(),
        ],
        [
            ColumnWidth::flex(4.0, 40.0).unwrap(),
            ColumnWidth::flex(2.0, 20.0).unwrap(),
        ],
    ] {
        let source = patterned_source(TableIndex::new(2), &widths, &projections);
        let layout = source.snapshot().layout_for(90.0).unwrap();
        let pair = [
            layout.metrics.extent_at(TableIndex::ZERO).unwrap(),
            layout.metrics.extent_at(TableIndex::new(1)).unwrap(),
        ];
        assert!(pair == [30.0, 60.0] || pair == [60.0, 30.0]);
        assert_eq!(layout.total_estimate, 90.0);
    }
}

#[test]
fn patterned_column_source_intrinsic_measurement_is_class_bounded_and_monotonic() {
    let widths = [
        ColumnWidth::fixed(10.0).unwrap(),
        ColumnWidth::intrinsic(20.0, 100.0).unwrap(),
        ColumnWidth::intrinsic(30.0, 80.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let source = patterned_source(TableIndex::new(12), &widths, &projections);
    let old = source.snapshot();
    let (changes_tx, changes_rx) = std::sync::mpsc::channel();
    let binding = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            let _ = changes_tx.send(change);
        }))
        .unwrap();
    assert_eq!(binding.snapshot.revisions(), old.revisions());

    let first_target = next_patterned_batch_target(&source);
    source
        .try_submit_measurements(patterned_measurement_batch(
            &source,
            Arc::from([
                ColumnMeasurement {
                    key: 1,
                    index: TableIndex::new(1),
                    extent: 70.0,
                },
                ColumnMeasurement {
                    key: 4,
                    index: TableIndex::new(4),
                    extent: 200.0,
                },
            ]),
        ))
        .unwrap();
    wait_for_patterned_batches(&source, first_target);

    let first_change = changes_rx.try_recv().expect("one metrics publication");
    let TableChangeSet::Columns(first_change) = first_change else {
        panic!("patterned measurements must publish a column change");
    };
    assert!(matches!(first_change.kind, ColumnChangeKind::Metrics(_)));
    assert_eq!(first_change.revisions.metrics, old.revisions().metrics + 1);
    assert!(changes_rx.try_recv().is_err());
    let first = source.snapshot();
    assert_eq!(first.revisions(), first_change.revisions);
    for index in [1, 4, 7, 10] {
        assert_eq!(
            first.metrics().extent_at(TableIndex::new(index)).unwrap(),
            100.0,
        );
    }
    assert_eq!(
        old.metrics().extent_at(TableIndex::new(1)).unwrap(),
        20.0,
        "the old immutable snapshot must not observe the class update",
    );

    let second_target = next_patterned_batch_target(&source);
    source
        .try_submit_measurements(patterned_measurement_batch(
            &source,
            Arc::from([
                ColumnMeasurement {
                    key: 1,
                    index: TableIndex::new(1),
                    extent: 40.0,
                },
                ColumnMeasurement {
                    key: 2,
                    index: TableIndex::new(2),
                    extent: 70.0,
                },
            ]),
        ))
        .unwrap();
    wait_for_patterned_batches(&source, second_target);
    let second_change = changes_rx
        .try_recv()
        .expect("one coalesced metrics publication");
    let TableChangeSet::Columns(second_change) = second_change else {
        panic!("patterned measurements must publish a column change");
    };
    assert_eq!(
        second_change.revisions.metrics,
        first.revisions().metrics + 1
    );
    assert!(changes_rx.try_recv().is_err());
    let second = source.snapshot();
    for index in [1, 4, 7, 10] {
        assert_eq!(
            second.metrics().extent_at(TableIndex::new(index)).unwrap(),
            100.0
        );
    }
    for index in [2, 5, 8, 11] {
        assert_eq!(
            second.metrics().extent_at(TableIndex::new(index)).unwrap(),
            70.0
        );
    }
    assert_eq!(second.intrinsic_class_count(), 2);
    assert_eq!(second.descriptor_projection_count(), 0);
    drop(binding.subscription);
}

#[test]
fn patterned_column_source_rejects_stale_or_mismatched_measurements() {
    let widths = [
        ColumnWidth::fixed(10.0).unwrap(),
        ColumnWidth::intrinsic(30.0, 100.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let source = patterned_source(TableIndex::new(10), &widths, &projections);
    let before = source.snapshot();
    let (changes_tx, changes_rx) = std::sync::mpsc::channel();
    let binding = source
        .subscribe_and_snapshot(Arc::new(move |change| {
            let _ = changes_tx.send(change);
        }))
        .unwrap();

    let target = next_patterned_batch_target(&source);
    source
        .try_submit_measurements(patterned_measurement_batch(
            &source,
            Arc::from([
                ColumnMeasurement {
                    key: 1,
                    index: TableIndex::new(3),
                    extent: 90.0,
                },
                ColumnMeasurement {
                    key: 999,
                    index: TableIndex::new(1),
                    extent: 90.0,
                },
                ColumnMeasurement {
                    key: 0,
                    index: TableIndex::ZERO,
                    extent: 90.0,
                },
                ColumnMeasurement {
                    key: 10,
                    index: TableIndex::new(10),
                    extent: 90.0,
                },
            ]),
        ))
        .unwrap();
    wait_for_patterned_batches(&source, target);

    assert_eq!(source.snapshot().revisions(), before.revisions());
    assert_eq!(
        source
            .snapshot()
            .metrics()
            .extent_at(TableIndex::new(1))
            .unwrap(),
        30.0,
    );
    assert!(changes_rx.try_recv().is_err());
    let stale = source
        .try_submit_measurements(ColumnMeasurementBatch::new(
            ColumnMeasurementOrigin::new(1, 0, 0),
            Arc::from([ColumnMeasurement {
                key: 1,
                index: TableIndex::new(1),
                extent: 90.0,
            }]),
        ))
        .unwrap_err();
    assert_eq!(stale.kind, TableErrorKind::StaleIntent);
    assert!(
        source
            .try_submit_measurements(patterned_measurement_batch(
                &source,
                Arc::from([ColumnMeasurement {
                    key: 1,
                    index: TableIndex::new(1),
                    extent: f64::NAN,
                }]),
            ))
            .is_err()
    );
    assert_eq!(source.descriptor_projection_count(), 0);
    drop(binding.subscription);
}

#[test]
fn patterned_column_source_projects_only_requested_descriptors() {
    let widths = [
        ColumnWidth::fixed(10.0).unwrap(),
        ColumnWidth::flex(2.0, 20.0).unwrap(),
        ColumnWidth::intrinsic(30.0, 100.0).unwrap(),
    ];
    let projections = Arc::new(AtomicUsize::new(0));
    let source = patterned_source(TableIndex::new(1_000_000_000), &widths, &projections);
    let snapshot = source.snapshot();
    let _ = snapshot.layout_summary();
    let _ = snapshot.layout_for(800.0).unwrap();
    assert_eq!(
        snapshot.column_key(TableIndex::new(900_000_000)),
        TableLoadState::Ready(900_000_000)
    );
    assert_eq!(snapshot.descriptor_projection_count(), 0);

    let requested = [900_000_000, 900_000_001, 900_000_000];
    let descriptors = requested
        .into_iter()
        .map(|index| match snapshot.descriptor(TableIndex::new(index)) {
            TableLoadState::Ready(descriptor) => descriptor,
            other => panic!("requested patterned descriptor must be ready, got {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        snapshot.descriptor_projection_count(),
        requested.len() as u64
    );
    assert_eq!(descriptors[0].key(), descriptors[2].key());
    assert_eq!(
        descriptors[0].accessible_label(),
        descriptors[2].accessible_label()
    );
    assert_eq!(descriptors[0].width(), descriptors[2].width());
    assert!(descriptors.iter().all(|descriptor| {
        descriptor.capabilities().resize_bounds.is_none() && !descriptor.capabilities().reorderable
    }));
    assert!(matches!(
        snapshot.descriptor(TableIndex::new(1_000_000_000)),
        TableLoadState::Empty,
    ));
    assert_eq!(
        snapshot.descriptor_projection_count(),
        requested.len() as u64
    );
}
