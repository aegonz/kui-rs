pub mod controlled;
pub mod operations;

use std::num::NonZeroU64;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kui::accessibility::{
    AccessibilityActionRequest, AccessibilityRevealAlignment, AccessibilityRole,
};
use kui::component::primitives::Empty;
use kui::component::{Accessible, AnyElement, AnyView, DirtyKind, Element};
use kui::composites::{
    AxisMeasurement, AxisPosition, GridPosition, RealizationBudget, ScrollPhysics,
    ScrollbarVisibility, TableIndex, VirtualGridElement,
};
use kui::interaction::ElementId;
use kui::layout::Size;
use kui::state::Observable;
use kui::{DynView, Reactive, ReactiveContext, RuntimeContext};
use kui_table::{
    ColumnCapabilities, ColumnMeasurement, ColumnMeasurementBatch, ColumnMeasurementOrigin,
    ColumnRevisions, ColumnWidth, DataChangeKind, DataRevisions, InMemoryFilter,
    InMemoryTableColumnSource, InMemoryTableControls, InMemoryTableDataSource, IntentReceipt,
    IntentState, IntentToken, PageRequest, PatternedTableColumnClass, PatternedTableColumnSource,
    RowHeight, SelectionRevisions, Table, TableColumnDescriptor, TableColumnSnapshot,
    TableColumnSource, TableDataError, TableDataSnapshot, TableDataSource, TableElement,
    TableHarnessDiagnostics, TableLoadState, TablePlaceholderKind, TableRetryRequest,
    TableSelectionController, TableViewportDemand,
};
use kui_test::Harness;

use controlled::{PendingDataPublication, SparseColumnSource, SparseDataSource, TestCell};
pub use controlled::{TestColumnKey, TestRowKey};

pub struct SourceFixture {
    data: Arc<SparseDataSource>,
    columns: Arc<SparseColumnSource>,
}

impl SourceFixture {
    pub fn new(rows: u64, columns: u64) -> Self {
        Self {
            data: Arc::new(SparseDataSource::new(rows, columns)),
            columns: Arc::new(SparseColumnSource::new(columns)),
        }
    }

    pub fn harness(&self, size: Size) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || -> Box<dyn AnyView> {
                Box::new(source_table(
                    Arc::clone(&data),
                    Arc::clone(&columns),
                    TableIndex::ZERO,
                ))
            })
    }

    pub fn configured_harness(
        &self,
        size: Size,
        configure: impl Fn(
            Table<TestCell, TestRowKey, TestColumnKey>,
        ) -> Table<TestCell, TestRowKey, TestColumnKey>
        + Send
        + Sync
        + 'static,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        let configure = Arc::new(configure);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || -> Box<dyn AnyView> {
                Box::new(configure(source_table(
                    Arc::clone(&data),
                    Arc::clone(&columns),
                    TableIndex::ZERO,
                )))
            })
    }

    pub fn budget_harness(
        &self,
        size: Size,
        frozen: TableIndex,
        max_frame_items: Observable<usize>,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let budget = RealizationBudget::try_new(ctx.read(&max_frame_items))
                            .expect("fixture realization budget must be non-zero");
                        Box::new(
                            source_table(Arc::clone(&data), Arc::clone(&columns), frozen)
                                .realization_budget(budget),
                        )
                    })
                }))
            })
    }

    pub fn configured_budget_harness(
        &self,
        size: Size,
        frozen: TableIndex,
        max_frame_items: Observable<usize>,
        configure: impl Fn(
            Table<TestCell, TestRowKey, TestColumnKey>,
        ) -> Table<TestCell, TestRowKey, TestColumnKey>
        + Send
        + Sync
        + 'static,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        let configure = Arc::new(configure);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || -> Box<dyn AnyView> {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let budget = RealizationBudget::try_new(ctx.read(&max_frame_items))
                        .expect("fixture realization budget must be non-zero");
                    DynView::new(Box::new(
                        configure(source_table(
                            Arc::clone(&data),
                            Arc::clone(&columns),
                            frozen,
                        ))
                        .realization_budget(budget),
                    ))
                }))
            })
    }

    pub fn dynamic_budget_frozen_harness(
        &self,
        size: Size,
        frozen: Observable<TableIndex>,
        max_frame_items: Observable<usize>,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let budget = RealizationBudget::try_new(ctx.read(&max_frame_items))
                            .expect("fixture realization budget must be non-zero");
                        Box::new(
                            source_table(
                                Arc::clone(&data),
                                Arc::clone(&columns),
                                ctx.read(&frozen),
                            )
                            .realization_budget(budget),
                        )
                    })
                }))
            })
    }

    pub fn conditional_harness(&self, show: Observable<bool>) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        if ctx.read(&show) {
                            Box::new(source_table(
                                Arc::clone(&data),
                                Arc::clone(&columns),
                                TableIndex::ZERO,
                            ))
                        } else {
                            Box::new(Empty)
                        }
                    })
                }))
            })
    }

    pub fn rebuilding_harness(&self, tick: Observable<u64>) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let _ = ctx.read(&tick);
                        Box::new(source_table(
                            Arc::clone(&data),
                            Arc::clone(&columns),
                            TableIndex::ZERO,
                        ))
                    })
                }))
            })
    }

    pub fn action_rebuilding_harness(
        &self,
        generation: Observable<u64>,
        activations: Arc<Mutex<Vec<u64>>>,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let current_generation = ctx.read(&generation);
                        let activations = Arc::clone(&activations);
                        let physics = if current_generation == 1 {
                            ScrollPhysics {
                                friction: 9.0,
                                ..ScrollPhysics::default()
                            }
                        } else {
                            ScrollPhysics::disabled()
                        };
                        let visibility = if current_generation == 1 {
                            ScrollbarVisibility::Always
                        } else {
                            ScrollbarVisibility::Hidden
                        };
                        Box::new(
                            source_table(Arc::clone(&data), Arc::clone(&columns), TableIndex::ZERO)
                                .physics(physics)
                                .scrollbar_visibility(visibility)
                                .on_cell_activate(move |_| {
                                    activations
                                        .lock()
                                        .expect("activation log poisoned")
                                        .push(current_generation);
                                }),
                        )
                    })
                }))
            })
    }

    pub fn action_only_rebuilding_harness(
        &self,
        generation: Observable<u64>,
        activations: Arc<Mutex<Vec<u64>>>,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let current_generation = ctx.read(&generation);
                        let activations = Arc::clone(&activations);
                        Box::new(
                            source_table(Arc::clone(&data), Arc::clone(&columns), TableIndex::ZERO)
                                .on_cell_activate(move |_| {
                                    activations
                                        .lock()
                                        .expect("activation log poisoned")
                                        .push(current_generation);
                                }),
                        )
                    })
                }))
            })
    }

    pub fn optional_action_harness(&self, enabled: Observable<bool>) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || -> Box<dyn AnyView> {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let table =
                        source_table(Arc::clone(&data), Arc::clone(&columns), TableIndex::ZERO);
                    DynView::new(if ctx.read(&enabled) {
                        Box::new(table.on_cell_activate(|_| {}))
                    } else {
                        Box::new(table)
                    })
                }))
            })
    }

    pub fn placeholder_rebuilding_harness(
        &self,
        generation: Observable<u64>,
        observations: Arc<Mutex<Vec<u64>>>,
    ) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let current_generation = ctx.read(&generation);
                        let observations = Arc::clone(&observations);
                        Box::new(
                            source_table(Arc::clone(&data), Arc::clone(&columns), TableIndex::ZERO)
                                .placeholder_builder(move |_| {
                                    observations
                                        .lock()
                                        .expect("placeholder observation log poisoned")
                                        .push(current_generation);
                                    Box::new(Empty)
                                }),
                        )
                    })
                }))
            })
    }

    pub fn replacement_harness(
        &self,
        replacement: &Self,
        use_replacement: Observable<bool>,
    ) -> Harness {
        let first_data = Arc::clone(&self.data);
        let first_columns = Arc::clone(&self.columns);
        let replacement_data = Arc::clone(&replacement.data);
        let replacement_columns = Arc::clone(&replacement.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        let (data, columns) = if ctx.read(&use_replacement) {
                            (
                                Arc::clone(&replacement_data),
                                Arc::clone(&replacement_columns),
                            )
                        } else {
                            (Arc::clone(&first_data), Arc::clone(&first_columns))
                        };
                        Box::new(source_table(data, columns, TableIndex::ZERO))
                    })
                }))
            })
    }

    pub fn error_recording_harness(&self, errors: Arc<Mutex<Vec<TableDataError>>>) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || -> Box<dyn AnyView> {
                let errors = Arc::clone(&errors);
                Box::new(
                    source_table(Arc::clone(&data), Arc::clone(&columns), TableIndex::ZERO)
                        .placeholder_builder(move |context| {
                            let error = match context.kind {
                                TablePlaceholderKind::RetryableError { error, .. }
                                | TablePlaceholderKind::PermanentError { error } => Some(error),
                                TablePlaceholderKind::Loading | TablePlaceholderKind::Empty => None,
                            };
                            if let Some(error) = error {
                                errors
                                    .lock()
                                    .expect("placeholder error log poisoned")
                                    .push(error.clone());
                            }
                            Box::new(Empty)
                        }),
                )
            })
    }

    pub fn frozen_harness(&self, size: Size, frozen: TableIndex) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || -> Box<dyn AnyView> {
                Box::new(source_table(
                    Arc::clone(&data),
                    Arc::clone(&columns),
                    frozen,
                ))
            })
    }

    pub fn publish_cell(&self, row: TableIndex, column: TableIndex, value: &str) {
        self.data.publish_cell(row, column, value);
    }

    pub fn data_source(&self) -> Arc<dyn TableDataSource<TestCell, TestRowKey, TestColumnKey>> {
        Arc::clone(&self.data) as Arc<dyn TableDataSource<TestCell, TestRowKey, TestColumnKey>>
    }

    pub fn column_source(&self) -> Arc<dyn kui_table::TableColumnSource<TestCell, TestColumnKey>> {
        Arc::clone(&self.columns) as Arc<dyn kui_table::TableColumnSource<TestCell, TestColumnKey>>
    }

    pub fn set_row_state(&self, row: TableIndex, state: TableLoadState<TestRowKey>) {
        self.data.set_row_state(row, state);
    }

    pub fn set_cell_state(
        &self,
        row: TableIndex,
        column: TableIndex,
        state: TableLoadState<TestCell>,
    ) {
        self.data.set_cell_state(row, column, state);
    }

    pub fn publish_row_state(&self, row: TableIndex, state: TableLoadState<TestRowKey>) {
        self.data.publish_row_state(row, state);
    }

    pub fn set_column_key(&self, column: TableIndex, state: TableLoadState<TestColumnKey>) {
        self.columns.set_column_key(column, state);
    }

    pub fn set_column_capabilities(&self, capabilities: ColumnCapabilities) {
        self.columns.set_capabilities(capabilities);
    }

    pub fn set_demand_generation(&self, demand_generation: u64) {
        self.data.set_demand_generation(demand_generation);
    }

    pub fn publish_data_ordering(&self) {
        self.data.publish_ordering();
    }

    pub fn publish_column_schema(&self) {
        self.columns.publish_schema();
    }

    pub fn publish_column_content(&self, column: TableIndex) {
        self.columns.publish_descriptor_content(column);
    }

    pub fn prepare_cell_publication(
        &self,
        row: TableIndex,
        column: TableIndex,
        value: &str,
    ) -> PendingDataPublication {
        self.data.prepare_cell_publication(row, column, value)
    }

    pub fn publish_cell_after_next_snapshot_capture(
        &self,
        row: TableIndex,
        column: TableIndex,
        value: &str,
    ) {
        self.data
            .publish_cell_after_next_snapshot_capture(row, column, value);
    }

    pub fn publish_cell_after_next_binding_snapshot_capture(
        &self,
        row: TableIndex,
        column: TableIndex,
        value: &str,
    ) {
        self.data
            .publish_cell_after_next_binding_snapshot_capture(row, column, value);
    }

    pub fn publish_without_pumping(
        &self,
        count: u64,
        kind: impl FnMut(u64) -> DataChangeKind<TestColumnKey>,
    ) {
        self.data.publish_many(count, kind);
    }

    pub fn publish_dimensions(&self, rows: u64, columns: u64) {
        self.data.publish_dimensions(rows, columns);
        self.columns.publish_dimensions(columns);
    }

    pub fn publish_column_change_on_data_stream(&self) {
        self.data.publish_column_change_on_data_stream();
    }

    pub fn publish_data_change_on_column_stream(&self) {
        self.columns.publish_data_change_on_column_stream();
    }

    pub fn last_demand(&self) -> Arc<TableViewportDemand<TestColumnKey>> {
        self.data.last_demand()
    }

    pub fn latest_demand(&self) -> Option<Arc<TableViewportDemand<TestColumnKey>>> {
        self.data.latest_demand()
    }

    pub fn retry_requests(&self) -> Vec<TableRetryRequest<TestColumnKey>> {
        self.data.retry_requests()
    }

    pub fn subscription_count(&self) -> usize {
        self.data.subscription_count() + self.columns.subscription_count()
    }

    pub fn active_demand_count(&self) -> usize {
        self.data.active_demand_count()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeterogeneousWidthPattern {
    FixedFlexIntrinsic,
    MixedFlexMinima,
}

#[derive(Clone, Copy, Debug)]
enum LargeColumnConfiguration {
    Fixed,
    Heterogeneous {
        block_size: usize,
        pattern: HeterogeneousWidthPattern,
    },
    Intrinsic {
        minimum: f64,
    },
}

pub struct LargeCountTableFixture {
    rows: u64,
    columns: u64,
    row_height: RowHeight,
    initial_row_measurements: Vec<(u64, f64)>,
    column_configuration: LargeColumnConfiguration,
    deep_position: Option<(u64, u64)>,
    viewport: Size,
}

impl LargeCountTableFixture {
    pub fn synthetic(rows: u64, columns: u64) -> Self {
        Self {
            rows,
            columns,
            row_height: RowHeight::uniform(24.0).expect("fixture row height must be valid"),
            initial_row_measurements: Vec::new(),
            column_configuration: LargeColumnConfiguration::Fixed,
            deep_position: None,
            viewport: Size::new(480.0, 300.0),
        }
    }

    #[must_use]
    pub fn estimated_rows(mut self, estimate: f64) -> Self {
        self.row_height =
            RowHeight::estimated(estimate).expect("fixture row estimate must be valid");
        self
    }

    #[must_use]
    pub fn row_measurement_blocks(
        mut self,
        blocks: impl IntoIterator<Item = (u64, Vec<f64>)>,
    ) -> Self {
        for (start, extents) in blocks {
            for (offset, extent) in extents.into_iter().enumerate() {
                let offset = u64::try_from(offset).expect("fixture row block exceeds u64");
                let row = start
                    .checked_add(offset)
                    .expect("fixture row measurement index exhausted");
                assert!(row < self.rows, "fixture row measurement must be in range");
                self.initial_row_measurements.push((row, extent));
            }
        }
        self
    }

    #[must_use]
    pub fn source_backed_column_blocks(
        mut self,
        block_size: usize,
        pattern: HeterogeneousWidthPattern,
    ) -> Self {
        assert!(block_size > 0, "fixture column block size must be nonzero");
        self.column_configuration = LargeColumnConfiguration::Heterogeneous {
            block_size,
            pattern,
        };
        self
    }

    #[must_use]
    pub fn intrinsic_columns(mut self, minimum: f64) -> Self {
        ColumnWidth::intrinsic(minimum, minimum * 4.0)
            .expect("fixture intrinsic bounds must be valid");
        self.column_configuration = LargeColumnConfiguration::Intrinsic { minimum };
        self
    }

    #[must_use]
    pub fn deep_position(mut self, row: u64, column: u64) -> Self {
        assert!(row < self.rows, "fixture deep row must be in range");
        assert!(
            column < self.columns,
            "fixture deep column must be in range"
        );
        self.deep_position = Some((row, column));
        self
    }

    #[must_use]
    pub fn viewport(mut self, width: f32, height: f32) -> Self {
        self.viewport = Size::new(width, height);
        self
    }

    pub fn harness(self) -> LargeCountHarness {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("large-count fixture runtime must build");
        let runtime_context = RuntimeContext::new(runtime.handle().clone());
        let classes = patterned_classes(self.column_configuration);
        let columns = Arc::new(
            PatternedTableColumnSource::new(
                runtime_context,
                TableIndex::new(self.columns),
                classes,
            )
            .expect("large-count fixture column source must be valid"),
        );
        let data = Arc::new(SparseDataSource::new(self.rows, self.columns));
        let table_data: Arc<dyn TableDataSource<TestCell, TestRowKey, TestColumnKey>> = data;
        let table_columns: Arc<dyn TableColumnSource<TestCell, TestColumnKey>> = columns.clone();
        let row_height = self.row_height;
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(self.viewport.width, self.viewport.height)
            .build(move || -> Box<dyn AnyView> {
                Box::new(
                    Table::new(Arc::clone(&table_data), Arc::clone(&table_columns))
                        .row_height(row_height)
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Hidden),
                )
            });
        harness.pump();
        if !self.initial_row_measurements.is_empty() {
            harness.publish_row_measurements(&self.initial_row_measurements);
            harness.pump();
        }
        if let Some((row, column)) = self.deep_position {
            harness.set_table_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(row), 0.0)
                    .expect("fixture deep row position must be valid"),
                columns: AxisPosition::new(TableIndex::new(column), 0.0)
                    .expect("fixture deep column position must be valid"),
            });
        }
        LargeCountHarness {
            harness,
            columns,
            runtime,
        }
    }
}

fn patterned_classes(
    configuration: LargeColumnConfiguration,
) -> Vec<PatternedTableColumnClass<TestCell, TestColumnKey>> {
    let widths = match configuration {
        LargeColumnConfiguration::Fixed => {
            vec![ColumnWidth::fixed(80.0).expect("fixture fixed width must be valid")]
        }
        LargeColumnConfiguration::Intrinsic { minimum } => vec![
            ColumnWidth::intrinsic(minimum, minimum * 4.0)
                .expect("fixture intrinsic width must be valid"),
        ],
        LargeColumnConfiguration::Heterogeneous {
            block_size,
            pattern,
        } => (0..block_size)
            .map(|slot| match pattern {
                HeterogeneousWidthPattern::FixedFlexIntrinsic => match slot % 3 {
                    0 => ColumnWidth::fixed(64.0 + (slot % 5) as f64 * 8.0)
                        .expect("fixture fixed width must be valid"),
                    1 => ColumnWidth::flex(1.0 + (slot % 4) as f64, 48.0 + (slot % 7) as f64 * 6.0)
                        .expect("fixture flex width must be valid"),
                    _ => ColumnWidth::intrinsic(
                        56.0 + (slot % 6) as f64 * 5.0,
                        256.0 + (slot % 4) as f64 * 16.0,
                    )
                    .expect("fixture intrinsic width must be valid"),
                },
                HeterogeneousWidthPattern::MixedFlexMinima => {
                    ColumnWidth::flex(1.0 + (slot % 8) as f64, 40.0 + (slot % 11) as f64 * 7.0)
                        .expect("fixture flex width must be valid")
                }
            })
            .collect(),
    };
    widths
        .into_iter()
        .enumerate()
        .map(|(slot, width)| {
            PatternedTableColumnClass::new(
                width,
                |index| TestColumnKey::new(index.get()),
                move |index, key| {
                    TableColumnDescriptor::text(
                        *key,
                        format!("Pattern {slot} column {}", index.get()),
                        width,
                        ColumnCapabilities::default(),
                    )
                },
            )
        })
        .collect()
}

pub struct LargeCountHarness {
    harness: Harness,
    columns: Arc<PatternedTableColumnSource<TestCell, TestColumnKey>>,
    runtime: tokio::runtime::Runtime,
}

impl LargeCountHarness {
    pub fn publish_row_measurements(&mut self, measurements: &[(u64, f64)]) {
        TableHarnessExt::publish_row_measurements(&mut self.harness, measurements);
    }

    pub fn first_realized_intrinsic_column_key(&mut self) -> TestColumnKey {
        TestColumnKey::new(self.harness.table_position().columns.leading().get())
    }

    pub fn column_width(&self, key: TestColumnKey) -> f64 {
        self.columns
            .snapshot()
            .metrics()
            .extent_at(TableIndex::new(key.get()))
            .expect("fixture column width must be available")
    }

    pub fn submit_column_measurements(&self, measurements: &[(TestColumnKey, f64)]) {
        let snapshot = self.columns.snapshot();
        let batch = ColumnMeasurementBatch::new(
            ColumnMeasurementOrigin::from_revisions(snapshot.revisions()),
            measurements
                .iter()
                .map(|(key, extent)| ColumnMeasurement {
                    key: *key,
                    index: TableIndex::new(key.get()),
                    extent: *extent,
                })
                .collect::<Vec<_>>(),
        );
        let target = self
            .columns
            .processed_measurement_batches()
            .checked_add(1)
            .expect("fixture measurement counter exhausted");
        self.columns
            .try_submit_measurements(batch)
            .expect("fixture intrinsic measurement submission must succeed");
        self.runtime
            .block_on(self.columns.wait_for_processed_measurement_batches(target));
    }
}

impl Deref for LargeCountHarness {
    type Target = Harness;

    fn deref(&self) -> &Self::Target {
        &self.harness
    }
}

impl DerefMut for LargeCountHarness {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.harness
    }
}

fn source_table(
    data: Arc<SparseDataSource>,
    columns: Arc<SparseColumnSource>,
    frozen: TableIndex,
) -> Table<TestCell, TestRowKey, TestColumnKey> {
    Table::new(data, columns)
        .frozen_columns(frozen)
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TestRow {
    pub ordinal: u64,
}

impl std::fmt::Display for TestRow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Row {}", self.ordinal)
    }
}

pub struct InMemorySourceFixture {
    runtime: tokio::runtime::Runtime,
    data: Arc<InMemoryTableDataSource<TestRow, TestRowKey, TestColumnKey>>,
    controls: InMemoryTableControls<TestRow, TestRowKey, TestColumnKey>,
    columns: Arc<InMemoryTableColumnSource<TestRow, TestColumnKey>>,
    selection: Arc<TableSelectionController<TestRowKey>>,
    tokens: AtomicU64,
}

impl InMemorySourceFixture {
    pub fn new(rows: u64, columns: u64) -> Self {
        Self::build(rows, columns, false)
    }

    /// A fixture whose data worker runs only in [`Self::upsert_inline`].
    pub fn new_paused(rows: u64, columns: u64) -> Self {
        Self::build(rows, columns, true)
    }

    fn build(rows: u64, columns: u64, paused: bool) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("fixture runtime must build");
        let runtime_context = RuntimeContext::new(runtime.handle().clone());
        let materialized_rows = (0..rows)
            .map(|ordinal| (TestRowKey::new(ordinal), TestRow { ordinal }))
            .collect();
        let data = if paused {
            InMemoryTableDataSource::new_with_paused_worker(
                runtime_context.clone(),
                materialized_rows,
            )
        } else {
            InMemoryTableDataSource::new(runtime_context.clone(), materialized_rows)
        };
        let data = Arc::new(data.expect("fixture rows must be valid"));
        let controls = data.controls();
        let descriptors = (0..columns)
            .map(|column| {
                TableColumnDescriptor::text(
                    TestColumnKey::new(column),
                    format!("Column {column}"),
                    ColumnWidth::fixed(80.0).expect("fixture width must be valid"),
                    ColumnCapabilities::default(),
                )
            })
            .collect();
        let columns = Arc::new(
            InMemoryTableColumnSource::new(runtime_context, descriptors)
                .expect("fixture columns must be valid"),
        );
        Self {
            runtime,
            data,
            controls,
            columns,
            selection: Arc::new(TableSelectionController::new()),
            tokens: AtomicU64::new(1),
        }
    }

    pub fn harness(&self, size: Size) -> Harness {
        let data = Arc::clone(&self.data);
        let columns = Arc::clone(&self.columns);
        let selection = Arc::clone(&self.selection);
        Harness::builder()
            .legacy_pump()
            .size(size.width, size.height)
            .build(move || -> Box<dyn AnyView> {
                Box::new(
                    Table::new(data.clone(), columns.clone())
                        .selection_controller(Arc::clone(&selection))
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Hidden),
                )
            })
    }

    pub fn selection(&self) -> &Arc<TableSelectionController<TestRowKey>> {
        &self.selection
    }

    pub fn data_revisions(&self) -> DataRevisions {
        self.data.snapshot().revisions()
    }

    pub fn column_revisions(&self) -> ColumnRevisions {
        self.columns.snapshot().revisions()
    }

    pub fn request_filter_and_wait(
        &self,
        predicate: impl Fn(&TestRow) -> bool + Send + Sync + 'static,
    ) {
        let token = self.next_token();
        let receipt = self
            .controls
            .request_filter(token, Some(Arc::new(predicate) as InMemoryFilter<TestRow>));
        self.settle(token, &receipt);
    }

    /// Upsert `rows` and run the paused worker's job on this thread, so the
    /// table's listener has the change when this returns.
    pub fn upsert_inline(&self, rows: impl IntoIterator<Item = (TestRowKey, TestRow)>) {
        let receipt = self.data.upsert(self.next_token(), rows);
        self.data.drain_worker_inline();
        assert_eq!(
            receipt
                .completion()
                .expect("the in-memory source accepts this intent")
                .state(),
            IntentState::Committed
        );
    }

    pub fn request_page_and_wait(&self, index: u64, size: NonZeroU64) {
        let token = self.next_token();
        let receipt = self
            .controls
            .request_page(PageRequest { token, index, size });
        self.settle(token, &receipt);
    }

    /// Block until an in-memory intent commits.
    fn settle(&self, token: IntentToken, receipt: &IntentReceipt) {
        assert_eq!(receipt.token(), token);
        let completion = receipt
            .completion()
            .expect("the in-memory source accepts this intent");
        assert_eq!(
            self.runtime.block_on(completion.settled()),
            IntentState::Committed
        );
    }

    pub fn last_demand(&self) -> Arc<TableViewportDemand<TestColumnKey>> {
        self.data
            .latest_demand()
            .expect("mounted in-memory table must publish demand")
    }

    fn next_token(&self) -> IntentToken {
        let value = self
            .tokens
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .expect("fixture intent tokens exhausted");
        IntentToken::new(value).expect("fixture intent tokens are nonzero")
    }
}

pub fn selection_revisions(fixture: &InMemorySourceFixture) -> SelectionRevisions {
    let data = fixture.data_revisions();
    let columns = fixture.column_revisions();
    SelectionRevisions {
        data_ordering: data.ordering,
        data_universe: data.universe,
        column_order: columns.order,
        column_schema: columns.schema,
    }
}

pub trait TableHarnessExt {
    fn table_diagnostics(&mut self) -> TableHarnessDiagnostics;
    fn table_element_id(&mut self) -> ElementId;
    fn set_table_position(&mut self, position: GridPosition);
    fn table_position(&mut self) -> GridPosition;
    fn focus_cell(&mut self, row: u64, column: u64);
    fn active_table_cell(&mut self) -> Option<(TableIndex, TableIndex)>;
    fn publish_row_measurements(&mut self, measurements: &[(u64, f64)]);
    fn retained_header_capacity(&mut self) -> usize;
    fn table_body_configuration(&mut self) -> (ScrollPhysics, ScrollbarVisibility, usize);
    fn accessibility_id_for_cell(&self, row: u64, column: u64) -> ElementId;
    fn accessibility_focus(&self) -> ElementId;
    fn reveal_active_table_cell(&mut self);
    fn dispatch_table_accessibility_request(&mut self, request: AccessibilityActionRequest);
    fn is_table_cell_realized(&self, row: u64, column: u64) -> bool;
    fn is_table_header_realized(&self, column: u64) -> bool;
}

impl TableHarnessExt for Harness {
    fn table_diagnostics(&mut self) -> TableHarnessDiagnostics {
        let spatial_bulk_rebuilds = self.spatial_index_bulk_rebuilds();
        let table = only_table(self);
        TableHarnessDiagnostics {
            spatial_bulk_rebuilds,
            table: table.diagnostics_snapshot(),
        }
    }

    fn table_element_id(&mut self) -> ElementId {
        Element::element_id(only_table(self))
    }

    fn set_table_position(&mut self, position: GridPosition) {
        let table_id = {
            let table = only_table_mut(self);
            table
                .set_position(position)
                .expect("fixture table position must be valid");
            Element::element_id(table)
        };
        let registry = self.container_mut().dirty_registry();
        registry.record_layout_changed(table_id);
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
    }

    fn table_position(&mut self) -> GridPosition {
        only_table(self).position()
    }

    fn focus_cell(&mut self, row: u64, column: u64) {
        only_table_mut(self).focus_cell(TableIndex::new(row), TableIndex::new(column));
    }

    fn active_table_cell(&mut self) -> Option<(TableIndex, TableIndex)> {
        only_table(self).active_cell()
    }

    fn publish_row_measurements(&mut self, measurements: &[(u64, f64)]) {
        let measurements = measurements
            .iter()
            .map(|(row, extent)| AxisMeasurement {
                index: TableIndex::new(*row),
                extent: *extent,
            })
            .collect::<Vec<_>>();
        let table_id = {
            let table = only_table_mut(self);
            table
                .apply_row_measurements_for_test(&measurements)
                .expect("fixture row measurements must be valid");
            Element::element_id(table)
        };
        let registry = self.container_mut().dirty_registry();
        registry.record_layout_changed(table_id);
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
    }

    fn retained_header_capacity(&mut self) -> usize {
        only_table(self).retained_header_capacity()
    }

    fn table_body_configuration(&mut self) -> (ScrollPhysics, ScrollbarVisibility, usize) {
        let body = Element::children(only_table(self))[0]
            .as_element()
            .as_any()
            .downcast_ref::<VirtualGridElement>()
            .expect("Table body must remain a VirtualGridElement");
        (
            body.physics(),
            body.scrollbar_visibility(),
            Element::children(body).len(),
        )
    }

    fn accessibility_id_for_cell(&self, row: u64, column: u64) -> ElementId {
        let tree = self.accessibility_tree();
        let mut matches = tree.nodes.iter().filter_map(|(id, node)| {
            (matches!(
                node.role(),
                accesskit::Role::Cell | accesskit::Role::RowHeader
            ) && node.row_index() == usize::try_from(row).ok()
                && node.column_index() == usize::try_from(column).ok())
            .then_some(ElementId::from_raw(id.0))
        });
        let id = matches.next().unwrap_or_else(|| {
            panic!("expected one realized Table cell at ({row}, {column}), found 0")
        });
        assert!(
            matches.next().is_none(),
            "expected one realized Table cell at ({row}, {column}), found multiple"
        );
        id
    }

    fn accessibility_focus(&self) -> ElementId {
        let tree = self.accessibility_tree();
        if let Some(active) = tree.nodes.iter().find_map(|(_, node)| {
            (node.role() == AccessibilityRole::Table.to_accesskit())
                .then(|| node.active_descendant())
                .flatten()
        }) {
            return ElementId::from_raw(active.0);
        }
        ElementId::from_raw(tree.focus.0)
    }

    fn reveal_active_table_cell(&mut self) {
        let (row, column) = self
            .active_table_cell()
            .expect("Table must have an active cell before reveal");
        self.dispatch_table_accessibility_request(AccessibilityActionRequest::RevealTableCell {
            row: row.get(),
            column: column.get(),
            alignment: AccessibilityRevealAlignment::Nearest,
        });
    }

    fn dispatch_table_accessibility_request(&mut self, request: AccessibilityActionRequest) {
        let (table_id, outcome) = {
            let table = only_table_mut(self);
            (
                Element::element_id(table),
                Accessible::perform_accessibility_action(table, &request),
            )
        };
        assert!(
            outcome.is_handled(),
            "Table accessibility request was ignored"
        );
        let registry = self.container_mut().dirty_registry();
        if outcome.needs_layout() {
            registry.record_layout_changed(table_id);
        }
        if outcome.needs_redraw() || outcome.needs_layout() {
            registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
        }
        if outcome.needs_accessibility() {
            registry.record_accessibility_changed(table_id);
        }
    }

    fn is_table_cell_realized(&self, row: u64, column: u64) -> bool {
        self.accessibility_tree().nodes.iter().any(|(_, node)| {
            matches!(
                node.role(),
                accesskit::Role::Cell | accesskit::Role::RowHeader
            ) && node.row_index() == usize::try_from(row).ok()
                && node.column_index() == usize::try_from(column).ok()
        })
    }

    fn is_table_header_realized(&self, column: u64) -> bool {
        self.accessibility_tree().nodes.iter().any(|(_, node)| {
            node.role() == AccessibilityRole::ColumnHeader.to_accesskit()
                && node.column_index() == usize::try_from(column).ok()
        })
    }
}

fn only_table(harness: &mut Harness) -> &TableElement {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("expected exactly one Table, found 0");
    let mut tables = Vec::new();
    collect_tables(root, &mut tables);
    assert_eq!(
        tables.len(),
        1,
        "expected exactly one Table, found {}",
        tables.len()
    );
    tables.pop().expect("table count was one")
}

fn collect_tables<'a>(element: &'a dyn AnyElement, tables: &mut Vec<&'a TableElement>) {
    if let Some(table) = element.as_any().downcast_ref::<TableElement>() {
        tables.push(table);
    }
    for child in element.children() {
        collect_tables(child.as_ref(), tables);
    }
}

fn only_table_mut(harness: &mut Harness) -> &mut TableElement {
    if harness.container_mut().reconciler().root().is_none() {
        harness.pump();
    }
    let root = harness
        .container_mut()
        .reconciler_mut()
        .root_mut()
        .expect("expected exactly one Table, found 0");
    let count = count_tables(root);
    assert_eq!(count, 1, "expected exactly one Table, found {count}");
    find_table_mut(root).expect("table count was one")
}

fn count_tables(element: &dyn AnyElement) -> usize {
    usize::from(element.as_any().is::<TableElement>())
        + element
            .children()
            .iter()
            .map(|child| count_tables(child.as_ref()))
            .sum::<usize>()
}

fn find_table_mut(element: &mut dyn AnyElement) -> Option<&mut TableElement> {
    if element.as_any().is::<TableElement>() {
        return element.as_any_mut().downcast_mut::<TableElement>();
    }
    for child in element.children_mut() {
        if let Some(table) = find_table_mut(child.as_element_mut()) {
            return Some(table);
        }
    }
    None
}
