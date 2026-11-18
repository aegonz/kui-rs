#![cfg(feature = "test-introspection")]

//! Host-routed interaction contracts for source-backed cells and scrollbars.

#[global_allocator]
static TEST_ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

pub mod support;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwap;
use kui::component::interactive::Clickable;
use kui::component::primitives::TextView;
use kui::component::{
    AnyElement, AnyView, BuildContext, DirtyKind, Element, EventTimestamp, InputEvent,
    InteractionModifiers, LayoutCtx, LayoutModifiers, VStack, View,
};
use kui::composites::{
    AxisExtents, AxisPosition, Button, CellVicinity, GridPosition, GridViewportState,
    RealizationBudget, ScrollOffset, ScrollPhysics, ScrollView, ScrollViewElement,
    ScrollbarVisibility, VirtualGridElement,
};
use kui::input::{CursorStyle, Key, Modifiers, MouseButton, NamedKey};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::style::{Color, Paint};
use kui::{DynView, Reactive, ReactiveContext, RectView, RuntimeContext, TableIndex};
use kui_table::{
    CellActionContext, ColumnCapabilities, ColumnChangeKind, ColumnChangeSet, ColumnLayoutSnapshot,
    ColumnLayoutSummary, ColumnMeasurementBatch, ColumnMeasurementOrigin, ColumnRevisions,
    ColumnWidth, InMemoryTableColumnSource, IntentReceipt, ReorderRequest, ResizeRequest,
    RowActionContext, SyntheticTableColumnSource, SyntheticTableDataSource, Table,
    TableChangeListener, TableChangeSet, TableColumnBinding, TableColumnDescriptor,
    TableColumnSnapshot, TableColumnSource, TableDataError, TableDataSource, TableErrorKind,
    TableLoadState, TableSelectionController, TableSourceBinding, TableStyle, TableSubscription,
};

use support::controlled::TestCell;
use support::operations::OperationFixture;
use support::{SourceFixture, TableHarnessExt, TestColumnKey, TestRowKey};

const ROW_HOVER: Color = Color::rgba(0x6a, 0xb0, 0xf3, 0x7f);

struct IntrinsicProbe {
    width: f32,
}

struct IntrinsicProbeElement {
    id: ElementId,
    width: f32,
}

struct DynamicIntrinsicProbe {
    width_bits: Arc<AtomicU32>,
}

struct DynamicIntrinsicProbeElement {
    id: ElementId,
    width_bits: Arc<AtomicU32>,
}

impl View for DynamicIntrinsicProbe {
    type Element = DynamicIntrinsicProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        DynamicIntrinsicProbeElement {
            id: ElementId::new(),
            width_bits: Arc::clone(&self.width_bits),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.width_bits = Arc::clone(&self.width_bits);
        false
    }
}

impl Element for DynamicIntrinsicProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(
            f32::from_bits(self.width_bits.load(Ordering::Relaxed)),
            24.0,
        ))
    }

    fn max_intrinsic_width(&self, _height: f32) -> f32 {
        f32::from_bits(self.width_bits.load(Ordering::Relaxed))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl View for IntrinsicProbe {
    type Element = IntrinsicProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        IntrinsicProbeElement {
            id: ElementId::new(),
            width: self.width,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.width.to_bits() != self.width.to_bits();
        element.width = self.width;
        changed
    }
}

impl Element for IntrinsicProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(self.width, 24.0))
    }

    fn max_intrinsic_width(&self, _height: f32) -> f32 {
        self.width
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

struct SaturatingColumnSource {
    inner: Arc<InMemoryTableColumnSource<TestCell, TestColumnKey>>,
    saturated: AtomicBool,
    attempts: AtomicUsize,
    batches: Mutex<Vec<ColumnMeasurementBatch<TestColumnKey>>>,
}

impl TableColumnSource<TestCell, TestColumnKey> for SaturatingColumnSource {
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<TestCell, TestColumnKey>> {
        self.inner.snapshot()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<TestColumnKey>>,
    ) -> Result<TableColumnBinding<TestCell, TestColumnKey>, TableDataError> {
        self.inner.subscribe_and_snapshot(listener)
    }

    fn request_resize(&self, request: ResizeRequest<TestColumnKey>) -> IntentReceipt {
        self.inner.request_resize(request)
    }

    fn request_reorder(&self, request: ReorderRequest<TestColumnKey>) -> IntentReceipt {
        self.inner.request_reorder(request)
    }

    fn try_submit_measurements(
        &self,
        batch: ColumnMeasurementBatch<TestColumnKey>,
    ) -> Result<(), TableDataError> {
        self.batches
            .lock()
            .expect("measurement batch log poisoned")
            .push(batch.clone());
        self.attempts.fetch_add(1, Ordering::Relaxed);
        if self.saturated.load(Ordering::Acquire) {
            return Err(TableDataError::would_block(
                "injected saturated measurement mailbox",
            ));
        }
        self.inner.try_submit_measurements(batch)
    }
}

#[derive(Clone)]
struct BarrierColumnSnapshot {
    descriptor: Arc<TableColumnDescriptor<TestCell, TestColumnKey>>,
    revisions: ColumnRevisions,
    metrics: kui::composites::AxisExtentSnapshot,
}

impl BarrierColumnSnapshot {
    fn new(
        descriptor: TableColumnDescriptor<TestCell, TestColumnKey>,
        revisions: ColumnRevisions,
    ) -> Self {
        Self {
            descriptor: Arc::new(descriptor),
            revisions,
            metrics: AxisExtents::uniform(TableIndex::new(1), 40.0)
                .unwrap()
                .snapshot(),
        }
    }
}

impl TableColumnSnapshot<TestCell, TestColumnKey> for BarrierColumnSnapshot {
    fn revisions(&self) -> ColumnRevisions {
        self.revisions
    }

    fn column_count(&self) -> TableIndex {
        TableIndex::new(1)
    }

    fn column_key(&self, column: TableIndex) -> TableLoadState<TestColumnKey> {
        if column == TableIndex::ZERO {
            TableLoadState::Ready(*self.descriptor.key())
        } else {
            TableLoadState::Empty
        }
    }

    fn descriptor(
        &self,
        column: TableIndex,
    ) -> TableLoadState<Arc<TableColumnDescriptor<TestCell, TestColumnKey>>> {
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
            fixed_and_min_total: 40.0,
            ..ColumnLayoutSummary::default()
        }
    }

    fn layout_for(&self, constraint_width: f64) -> Result<ColumnLayoutSnapshot, TableDataError> {
        Ok(ColumnLayoutSnapshot {
            revisions: self.revisions,
            constraint_width,
            metrics: self.metrics.clone(),
            total_estimate: 40.0,
        })
    }

    fn layout_for_resize_preview(
        &self,
        _constraint_width: f64,
        _column: &TestColumnKey,
        _observed_index: TableIndex,
        _width: f64,
    ) -> Result<ColumnLayoutSnapshot, TableDataError> {
        Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "barrier columns are immutable",
        ))
    }

    fn display_index_of(&self, key: &TestColumnKey) -> Option<TableIndex> {
        (key == self.descriptor.key()).then_some(TableIndex::ZERO)
    }
}

struct BarrierColumnInner {
    snapshot: ArcSwap<BarrierColumnSnapshot>,
    listeners: Mutex<Vec<TableChangeListener<TableChangeSet<TestColumnKey>>>>,
    batches: Mutex<Vec<ColumnMeasurementBatch<TestColumnKey>>>,
    sequence: AtomicU64,
}

#[derive(Clone)]
struct BarrierColumnSource {
    inner: Arc<BarrierColumnInner>,
}

struct StoredBarrierColumnChange {
    change: TableChangeSet<TestColumnKey>,
}

impl BarrierColumnSource {
    fn new(descriptor: TableColumnDescriptor<TestCell, TestColumnKey>) -> Self {
        Self {
            inner: Arc::new(BarrierColumnInner {
                snapshot: ArcSwap::from_pointee(BarrierColumnSnapshot::new(
                    descriptor,
                    ColumnRevisions::default(),
                )),
                listeners: Mutex::new(Vec::new()),
                batches: Mutex::new(Vec::new()),
                sequence: AtomicU64::new(0),
            }),
        }
    }

    fn store_descriptor_before_enqueue(
        &self,
        descriptor: TableColumnDescriptor<TestCell, TestColumnKey>,
    ) -> StoredBarrierColumnChange {
        let old = self.inner.snapshot.load_full();
        let revisions = ColumnRevisions {
            content: old.revisions.content + 1,
            ..old.revisions
        };
        self.inner
            .snapshot
            .store(Arc::new(BarrierColumnSnapshot::new(descriptor, revisions)));
        let sequence = self.inner.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        StoredBarrierColumnChange {
            change: TableChangeSet::Columns(ColumnChangeSet {
                sequence,
                revisions,
                kind: ColumnChangeKind::Descriptors(smallvec::smallvec![
                    kui::composites::AxisRange::from_u64(0, 1).unwrap()
                ]),
                metric_damage: None,
            }),
        }
    }

    fn dispatch(&self, stored: StoredBarrierColumnChange) {
        let listeners = self
            .inner
            .listeners
            .lock()
            .expect("barrier listener log poisoned")
            .clone();
        for listener in listeners {
            listener(stored.change.clone());
        }
    }

    fn clear_batches(&self) {
        self.inner
            .batches
            .lock()
            .expect("barrier batch log poisoned")
            .clear();
    }
}

impl TableColumnSource<TestCell, TestColumnKey> for BarrierColumnSource {
    fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<TestCell, TestColumnKey>> {
        self.inner.snapshot.load_full()
    }

    fn subscribe_and_snapshot(
        &self,
        listener: TableChangeListener<TableChangeSet<TestColumnKey>>,
    ) -> Result<TableColumnBinding<TestCell, TestColumnKey>, TableDataError> {
        let mut listeners = self
            .inner
            .listeners
            .lock()
            .expect("barrier listener log poisoned");
        let snapshot: Arc<dyn TableColumnSnapshot<TestCell, TestColumnKey>> =
            self.inner.snapshot.load_full();
        listeners.push(listener);
        Ok(TableSourceBinding::new(
            snapshot,
            TableSubscription::empty(),
        ))
    }

    fn request_resize(&self, request: ResizeRequest<TestColumnKey>) -> IntentReceipt {
        IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("barrier columns are immutable"),
        }
    }

    fn request_reorder(&self, request: ReorderRequest<TestColumnKey>) -> IntentReceipt {
        IntentReceipt::Rejected {
            token: request.token,
            error: TableDataError::invalid("barrier columns are immutable"),
        }
    }

    fn try_submit_measurements(
        &self,
        batch: ColumnMeasurementBatch<TestColumnKey>,
    ) -> Result<(), TableDataError> {
        let revisions = self.inner.snapshot.load().revisions;
        if !batch.origin().matches(revisions) {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "barrier measurement origin is stale",
            ));
        }
        self.inner
            .batches
            .lock()
            .expect("barrier batch log poisoned")
            .push(batch);
        Ok(())
    }
}

fn barrier_intrinsic_descriptor(
    header_width: f32,
    body_width: f32,
) -> TableColumnDescriptor<TestCell, TestColumnKey> {
    TableColumnDescriptor::custom(
        TestColumnKey::new(0),
        "barrier intrinsic column",
        ColumnWidth::intrinsic(40.0, 240.0).unwrap(),
        ColumnCapabilities::default(),
        Arc::new(move |_| {
            Box::new(IntrinsicProbe {
                width: header_width,
            }) as Box<dyn AnyView>
        }),
        Arc::new(move |_| Box::new(IntrinsicProbe { width: body_width }) as Box<dyn AnyView>),
        Arc::new(|input: &TestCell| Arc::<str>::from(input.to_string())),
    )
}

#[test]
fn stored_column_snapshot_without_queued_publication_resets_before_stamping_measurements() {
    let fixture = SourceFixture::new(100, 1);
    let columns = Arc::new(BarrierColumnSource::new(barrier_intrinsic_descriptor(
        180.0, 220.0,
    )));
    let data = fixture.data_source();
    let erased: Arc<dyn TableColumnSource<TestCell, TestColumnKey>> = columns.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&erased))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            ) as Box<dyn AnyView>
        });
    harness.pump();
    let before = harness.table_diagnostics();
    columns.clear_batches();

    let stored = columns.store_descriptor_before_enqueue(barrier_intrinsic_descriptor(80.0, 90.0));
    let table_id = harness.table_element_id();
    {
        let registry = harness.container_mut().dirty_registry();
        registry.record_layout_changed(table_id);
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
    }
    harness.pump();

    let after_store = harness.table_diagnostics();
    assert_eq!(
        after_store.full_window_resets,
        before.full_window_resets + 1
    );
    let batches = columns
        .inner
        .batches
        .lock()
        .expect("barrier batch log poisoned");
    let batch = batches
        .last()
        .expect("new-lineage layout submits measurements");
    assert_eq!(
        batch.origin(),
        ColumnMeasurementOrigin::from_revisions(columns.inner.snapshot.load().revisions),
    );
    assert_eq!(batch.measurements().len(), 1);
    assert_eq!(
        batch.measurements()[0].extent,
        90.0,
        "the rebuilt 90px body must win over the new 80px header; the retired 220px body may not be restamped",
    );
    drop(batches);

    columns.dispatch(stored);
    harness.pump();
    assert_eq!(
        harness.table_diagnostics().full_window_resets,
        after_store.full_window_resets,
        "the delayed exact publication must preserve its targeted descriptor damage",
    );
}

#[test]
fn stored_data_snapshot_without_queued_publication_resets_retained_cells() {
    let fixture = SourceFixture::new(100, 1);
    let mut harness = fixture.harness(Size::new(320.0, 180.0));
    harness.pump();
    assert!(harness.snapshot().find_text("cell").is_some());
    let before = harness.table_diagnostics();

    let stored =
        fixture.prepare_cell_publication(TableIndex::ZERO, TableIndex::ZERO, "new-live-cell");
    let table_id = harness.table_element_id();
    {
        let registry = harness.container_mut().dirty_registry();
        registry.record_layout_changed(table_id);
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
    }
    harness.pump();

    let after_store = harness.table_diagnostics();
    assert_eq!(
        after_store.full_window_resets,
        before.full_window_resets + 1
    );
    assert!(
        harness.snapshot().find_text("new-live-cell").is_some(),
        "the unaccounted live data snapshot must rebuild the retained old cell",
    );

    stored.dispatch();
    harness.pump();
    assert_eq!(
        harness.table_diagnostics().full_window_resets,
        after_store.full_window_resets,
        "the delayed exact cell publication must retain its targeted damage",
    );
}

fn row_hover_rects(harness: &mut kui_test::Harness) -> Vec<Rect> {
    harness
        .snapshot()
        .rects()
        .into_iter()
        .filter(|primitive| primitive.fill == Some(Paint::Solid(ROW_HOVER)))
        .map(kui::render::RectPrimitive::cached_aabb)
        .collect()
}

fn one_warm_selection_drag_update_allocations(rows: u64, columns: u64) -> usize {
    let fixture = SourceFixture::new(rows, columns);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    harness.mouse_down(MouseButton::Left, 120.0, 100.0);
    harness.move_mouse(200.0, 150.0);
    harness.move_mouse(240.0, 170.0);

    let before = kui::alloc_counter::AllocSnapshot::current_thread();
    let _ = harness
        .container_mut()
        .handle_input_outcome(InputEvent::MouseMoved {
            x: 340.0,
            y: 230.0,
            timestamp: EventTimestamp::now(),
        });
    let allocations = kui::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
    let publication_allocations = harness.table_diagnostics().selection_update_allocations as usize;
    assert_eq!(
        selection.snapshot().cells.active,
        Some((TableIndex::new(7), TableIndex::new(4))),
        "the measured move must cross both a logical row and column",
    );
    assert_eq!(
        allocations.allocs, publication_allocations,
        "gesture routing and realized-target pin lookup must add no allocations around publication",
    );

    harness.pump();
    harness.mouse_up(MouseButton::Left, 340.0, 230.0);
    assert_eq!(selection.snapshot().cells.regions.region_count(), 1);
    allocations.allocs
}

#[test]
fn warm_single_rectangle_drag_has_fixed_current_thread_allocation_cost() {
    let viewport_sized = one_warm_selection_drag_update_allocations(100, 100);
    let unbounded = one_warm_selection_drag_update_allocations(1_000_000, 100_000);

    assert_eq!(
        unbounded, viewport_sized,
        "a warm drag update must allocate by interaction publication, not by logical table area",
    );
    // The one required allocation is the Arc-backed immutable snapshot.
    // Gesture scratch, one-region change detail, an already-realized active
    // pin, and the warmed paint/accessibility dirty lanes all reuse inline or
    // retained storage; none scale with selected area.
    assert!(
        viewport_sized <= 1,
        "a warm single-rectangle drag update exceeded its fixed allocation envelope: \
         {viewport_sized} allocations",
    );
}

fn click_at_with_modifiers(harness: &mut kui_test::Harness, x: f32, y: f32, modifiers: Modifiers) {
    for pressed in [true, false] {
        let _ = harness.dispatch(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            modifiers,
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
    }
}

fn pump_until_key_width_exceeds(
    harness: &mut kui_test::Harness,
    key: &str,
    minimum: f32,
    context: &str,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let width = harness
            .find_by_key(key.to_owned())
            .bounds
            .expect("intrinsic probe is realized")
            .width();
        if width > minimum {
            return;
        }
        if harness.dirty_registry().has_dirty() {
            harness.pump_until_idle();
            continue;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for Table source wake: {context}",
        );
        std::thread::yield_now();
    }
}

#[test]
fn row_hover_is_one_table_owned_quad_without_cell_remounts() {
    let fixture = SourceFixture::new(1_000_000, 1_000_000);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), |table| {
        table.style(TableStyle::default().row_hover_background(ROW_HOVER))
    });
    harness.pump();
    let before = harness.table_diagnostics();

    harness.move_mouse(120.0, 100.0);

    let hovered = row_hover_rects(&mut harness);
    assert_eq!(
        hovered.len(),
        1,
        "row hover must be one Table-owned quad, never one allocation/state slot per cell",
    );
    assert!(hovered[0].contains(kui::layout::Point::new(120.0, 100.0)));
    assert_eq!(harness.current_cursor(), CursorStyle::Pointer);
    let after = harness.table_diagnostics();
    assert_eq!(after.body_mounts, before.body_mounts);
    assert_eq!(after.body_unmounts, before.body_unmounts);

    harness.move_mouse(120.0, 128.0);
    let next = row_hover_rects(&mut harness);
    assert_eq!(next.len(), 1);
    assert_ne!(next[0].top(), hovered[0].top());

    let _ = harness.dispatch(InputEvent::MouseLeft {
        timestamp: EventTimestamp::now(),
    });
    harness.pump();
    assert!(row_hover_rects(&mut harness).is_empty());
}

#[test]
fn row_hover_repaints_through_its_outcome_without_a_whole_tree_paint_clear() {
    let fixture = SourceFixture::new(1_000, 20);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), |table| {
        table.style(TableStyle::default().row_hover_background(ROW_HOVER))
    });
    harness.pump();
    harness.move_mouse(120.0, 100.0);
    let hovered = row_hover_rects(&mut harness);
    assert_eq!(hovered.len(), 1);
    let overrides = harness.paint_clear_overrides();

    // Row to row inside the body: a paint-only hover change the Table
    // reports through its event outcome. Its frame keeps the scoped
    // paint-flag clear (no handler-side mark forced the whole-tree walk)
    // and still paints the new row.
    harness.move_mouse(120.0, 128.0);
    let next = row_hover_rects(&mut harness);
    assert_eq!(next.len(), 1);
    assert_ne!(next[0].top(), hovered[0].top());
    assert!(next[0].contains(kui::layout::Point::new(120.0, 128.0)));
    harness.move_mouse(120.0, 156.0);
    let last = row_hover_rects(&mut harness);
    assert_eq!(last.len(), 1);
    assert!(last[0].contains(kui::layout::Point::new(120.0, 156.0)));
    assert_eq!(
        harness.paint_clear_overrides(),
        overrides,
        "a hover change must not force the whole-tree paint-flag clear",
    );
}

#[test]
fn mixed_fixed_intrinsic_and_flex_columns_keep_header_and_body_aligned() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("column measurement runtime builds");
    let fixture = SourceFixture::new(100, 4);
    let widths = [
        ColumnWidth::fixed(80.0).unwrap(),
        ColumnWidth::intrinsic(40.0, 200.0).unwrap(),
        ColumnWidth::flex(1.0, 60.0).unwrap(),
        ColumnWidth::fixed(80.0).unwrap(),
    ];
    let header_labels = [
        "fixed-header",
        "intrinsic header with deliberately very wide content",
        "flex-header",
        "tail-header",
    ];
    let descriptors = (0..4)
        .map(|index| {
            let header_key = format!("mixed-header-{index}");
            let body_key = format!("mixed-body-{index}");
            let header_intrinsic = if index == 1 { 180.0 } else { 20.0 };
            let body_intrinsic = if index == 1 { 190.0 } else { 20.0 };
            TableColumnDescriptor::custom(
                TestColumnKey::new(index as u64),
                header_labels[index],
                widths[index],
                ColumnCapabilities::default(),
                Arc::new(move |_| {
                    Box::new(
                        IntrinsicProbe {
                            width: header_intrinsic,
                        }
                        .key(header_key.clone()),
                    ) as Box<dyn AnyView>
                }),
                Arc::new(move |_| {
                    Box::new(
                        IntrinsicProbe {
                            width: body_intrinsic,
                        }
                        .key(body_key.clone()),
                    ) as Box<dyn AnyView>
                }),
                Arc::new(|input: &TestCell| Arc::<str>::from(input.to_string())),
            )
        })
        .collect();
    let columns = Arc::new(
        InMemoryTableColumnSource::new(RuntimeContext::new(runtime.handle().clone()), descriptors)
            .expect("mixed column source is valid"),
    );
    let before = columns.snapshot().revisions();
    let data = fixture.data_source();
    let erased_columns: Arc<dyn TableColumnSource<TestCell, TestColumnKey>> = columns.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(600.0, 220.0)
        .build(move || {
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&erased_columns))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            ) as Box<dyn AnyView>
        });
    harness.pump_until_idle();
    runtime
        .block_on(async {
            tokio::time::timeout(
                Duration::from_secs(2),
                columns.wait_for_revision(|revision| revision.metrics > before.metrics),
            )
            .await
        })
        .expect("intrinsic report must publish within the deterministic test timeout");
    pump_until_key_width_exceeds(
        &mut harness,
        "mixed-header-1",
        40.0,
        "intrinsic metrics publication must reach the mounted Table route",
    );

    for index in 0..4 {
        let header = harness
            .find_by_key(format!("mixed-header-{index}"))
            .bounds
            .expect("mixed header is realized");
        let body = harness
            .find_by_key(format!("mixed-body-{index}"))
            .bounds
            .expect("matching mixed body cell is realized");
        assert_eq!(header.left(), body.left());
        assert_eq!(header.width(), body.width());
    }
    let intrinsic = harness
        .find_by_key("mixed-header-1".to_owned())
        .bounds
        .expect("intrinsic header is realized");
    let flex = harness
        .find_by_key("mixed-header-2".to_owned())
        .bounds
        .expect("flex header is realized");
    assert!(
        (intrinsic.width() - 190.0).abs() < 0.01,
        "the 190px body intrinsic maximum must win over the narrower header and minimum; got {}",
        intrinsic.width(),
    );
    assert!(flex.width() > 60.0);
    assert_eq!(harness.table_position().columns.leading(), TableIndex::ZERO);
}

#[test]
fn persistent_would_block_reaches_idle_and_retries_on_attributed_layout() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("column measurement runtime builds");
    let fixture = SourceFixture::new(100, 1);
    let header_width = Arc::new(AtomicU32::new(180.0_f32.to_bits()));
    let body_width = Arc::new(AtomicU32::new(210.0_f32.to_bits()));
    let header_probe = Arc::clone(&header_width);
    let body_probe = Arc::clone(&body_width);
    let descriptor = TableColumnDescriptor::custom(
        TestColumnKey::new(0),
        "intrinsic-retry-header",
        ColumnWidth::intrinsic(40.0, 240.0).unwrap(),
        ColumnCapabilities::default(),
        Arc::new(move |_| {
            Box::new(DynamicIntrinsicProbe {
                width_bits: Arc::clone(&header_probe),
            }) as Box<dyn AnyView>
        }),
        Arc::new(move |_| {
            Box::new(DynamicIntrinsicProbe {
                width_bits: Arc::clone(&body_probe),
            }) as Box<dyn AnyView>
        }),
        Arc::new(|input: &TestCell| Arc::<str>::from(input.to_string())),
    );
    let inner = Arc::new(
        InMemoryTableColumnSource::new(
            RuntimeContext::new(runtime.handle().clone()),
            vec![descriptor],
        )
        .expect("intrinsic retry source is valid"),
    );
    let before = inner.snapshot().revisions();
    let columns = Arc::new(SaturatingColumnSource {
        inner: Arc::clone(&inner),
        saturated: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
        batches: Mutex::new(Vec::new()),
    });
    let data = fixture.data_source();
    let erased: Arc<dyn TableColumnSource<TestCell, TestColumnKey>> = columns.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&erased))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            ) as Box<dyn AnyView>
        });

    harness.pump();
    assert_eq!(columns.attempts.load(Ordering::Relaxed), 1);
    let table_id = harness.table_element_id();
    assert!(
        !harness.is_layout_changed(table_id),
        "WouldBlock alone must not self-attribute another Table layout",
    );
    assert!(!harness.is_paint_dirty(table_id));
    harness.pump_until_idle();
    assert_eq!(columns.attempts.load(Ordering::Relaxed), 1);
    assert!(!harness.has_any_pending_dirty_work());

    header_width.store(80.0_f32.to_bits(), Ordering::Relaxed);
    body_width.store(90.0_f32.to_bits(), Ordering::Relaxed);
    columns.saturated.store(false, Ordering::Release);
    {
        let registry = harness.container_mut().dirty_registry();
        registry.record_layout_changed(table_id);
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
    }
    harness.pump();
    assert_eq!(columns.attempts.load(Ordering::Relaxed), 2);
    runtime
        .block_on(async {
            tokio::time::timeout(
                Duration::from_secs(2),
                inner.wait_for_revision(|revision| revision.metrics > before.metrics),
            )
            .await
        })
        .expect("retried intrinsic batch publishes");

    let batches = columns
        .batches
        .lock()
        .expect("measurement batch log poisoned");
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0], batches[1]);
    assert_eq!(batches[0].measurements().len(), 1);
    assert_eq!(batches[0].measurements()[0].extent, 210.0);
}

#[test]
fn saturated_intrinsic_retry_does_not_launder_stale_measurements_across_lineage() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("column measurement runtime builds");
    let fixture = SourceFixture::new(100, 1);
    let header_width = Arc::new(AtomicU32::new(180.0_f32.to_bits()));
    let body_width = Arc::new(AtomicU32::new(210.0_f32.to_bits()));
    let make_descriptor = |label: &'static str| {
        let header_probe = Arc::clone(&header_width);
        let body_probe = Arc::clone(&body_width);
        TableColumnDescriptor::custom(
            TestColumnKey::new(0),
            label,
            ColumnWidth::intrinsic(40.0, 240.0).unwrap(),
            ColumnCapabilities::default(),
            Arc::new(move |_| {
                Box::new(DynamicIntrinsicProbe {
                    width_bits: Arc::clone(&header_probe),
                }) as Box<dyn AnyView>
            }),
            Arc::new(move |_| {
                Box::new(DynamicIntrinsicProbe {
                    width_bits: Arc::clone(&body_probe),
                }) as Box<dyn AnyView>
            }),
            Arc::new(|input: &TestCell| Arc::<str>::from(input.to_string())),
        )
    };
    let inner = Arc::new(
        InMemoryTableColumnSource::new(
            RuntimeContext::new(runtime.handle().clone()),
            vec![make_descriptor("old intrinsic header")],
        )
        .expect("intrinsic retry source is valid"),
    );
    let initial = inner.snapshot().revisions();
    let columns = Arc::new(SaturatingColumnSource {
        inner: Arc::clone(&inner),
        saturated: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
        batches: Mutex::new(Vec::new()),
    });
    let data = fixture.data_source();
    let erased: Arc<dyn TableColumnSource<TestCell, TestColumnKey>> = columns.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&erased))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            ) as Box<dyn AnyView>
        });

    harness.pump();
    assert_eq!(columns.attempts.load(Ordering::Relaxed), 1);
    header_width.store(80.0_f32.to_bits(), Ordering::Relaxed);
    body_width.store(90.0_f32.to_bits(), Ordering::Relaxed);
    inner
        .controls()
        .replace_descriptors(vec![make_descriptor("new intrinsic header")])
        .unwrap();
    assert_eq!(inner.snapshot().revisions().content, initial.content + 1);
    columns.saturated.store(false, Ordering::Release);

    harness.pump();
    runtime
        .block_on(async {
            tokio::time::timeout(
                Duration::from_secs(2),
                inner.wait_for_revision(|revision| revision.metrics > initial.metrics),
            )
            .await
        })
        .expect("current-lineage intrinsic batch publishes");

    assert_eq!(
        inner
            .snapshot()
            .metrics()
            .extent_at(TableIndex::ZERO)
            .unwrap(),
        90.0,
        "the saturated 210px measurement from the old descriptor lineage must be discarded",
    );
    let batches = columns
        .batches
        .lock()
        .expect("measurement batch log poisoned");
    assert_eq!(batches.len(), 2);
    assert_ne!(batches[0].origin(), batches[1].origin());
    assert_eq!(batches[0].measurements()[0].extent, 210.0);
    assert_eq!(batches[1].measurements()[0].extent, 90.0);
}

#[test]
fn deep_frozen_and_reordered_cells_route_current_stable_keys() {
    let fixture = OperationFixture::new(1_000_000, 1_000);
    fixture.columns.publish_reorder(900, Some(0));
    let expected_scrolling = match fixture.columns.snapshot().column_key(TableIndex::new(500)) {
        TableLoadState::Ready(key) => key,
        state => panic!("deep scrolling key must be ready, got {state:?}"),
    };
    let activations = Arc::new(Mutex::new(Vec::<CellActionContext<u64, u64>>::new()));
    let recorded = Arc::clone(&activations);
    let data: Arc<dyn TableDataSource<String, u64, u64>> = fixture.data.clone();
    let columns: Arc<dyn TableColumnSource<String, u64>> = fixture.columns.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(400.0, 180.0)
        .build(move || {
            let recorded = Arc::clone(&recorded);
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&columns))
                    .frozen_columns(TableIndex::new(2))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .on_cell_activate(move |context| {
                        recorded
                            .lock()
                            .expect("deep activation log poisoned")
                            .push(context);
                    }),
            ) as Box<dyn AnyView>
        });
    harness.pump();
    harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900_000), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(500), 0.0).unwrap(),
    });
    harness.pump();

    harness.click_at(40.0, 44.0);
    harness.click_at(200.0, 44.0);
    let activations = activations.lock().expect("deep activation log poisoned");
    assert_eq!(activations.len(), 2);
    assert_eq!(activations[0].row_key, 900_000);
    assert_eq!(activations[0].column_key, 900);
    assert_eq!(activations[0].display_column, TableIndex::ZERO);
    assert_eq!(activations[1].row_key, 900_000);
    assert_eq!(activations[1].column_key, expected_scrolling);
    assert_eq!(activations[1].display_column, TableIndex::new(500));
}

#[test]
fn enter_action_uses_the_stable_column_key_after_source_reorder() {
    let fixture = OperationFixture::new(20, 3);
    let actions = Arc::new(Mutex::new(Vec::<CellActionContext<u64, u64>>::new()));
    let recorded = Arc::clone(&actions);
    let data: Arc<dyn TableDataSource<String, u64, u64>> = fixture.data.clone();
    let columns: Arc<dyn TableColumnSource<String, u64>> = fixture.columns.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            let recorded = Arc::clone(&recorded);
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&columns))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .on_cell_activate(move |context| {
                        recorded
                            .lock()
                            .expect("stable action log poisoned")
                            .push(context);
                    }),
            ) as Box<dyn AnyView>
        });
    harness.pump();

    fixture.columns.publish_reorder(1, Some(0));
    harness.pump();
    harness.click_at(40.0, 44.0);
    actions.lock().expect("stable action log poisoned").clear();

    harness.press_key(Key::Named(NamedKey::Enter));

    assert_eq!(
        actions
            .lock()
            .expect("stable action log poisoned")
            .as_slice(),
        &[CellActionContext {
            row_key: 0,
            column_key: 1,
            display_row: TableIndex::ZERO,
            display_column: TableIndex::ZERO,
            modifiers: kui::input::Modifiers::default(),
        }],
    );
}

#[test]
fn bound_selection_is_authoritative_after_external_clear_and_revision_reset() {
    let fixture = SourceFixture::new(20, 3);
    let selection = Arc::new(TableSelectionController::new());
    let actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let retained_selection = Arc::clone(&selection);
    let recorded_actions = Arc::clone(&actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded_actions = Arc::clone(&recorded_actions);
        table
            .selection_controller(Arc::clone(&retained_selection))
            .on_cell_activate(move |context| {
                recorded_actions
                    .lock()
                    .expect("authoritative selection action log poisoned")
                    .push(context);
            })
    });
    harness.pump();

    harness.click_at(40.0, 44.0);
    actions
        .lock()
        .expect("authoritative selection action log poisoned")
        .clear();
    selection.clear();
    harness.press_key(Key::Named(NamedKey::Enter));
    assert!(
        actions
            .lock()
            .expect("authoritative selection action log poisoned")
            .is_empty(),
        "external clear must synchronously remove the keyboard action target",
    );
    harness.pump();
    assert_eq!(harness.active_table_cell(), None);

    harness.click_at(40.0, 44.0);
    actions
        .lock()
        .expect("authoritative selection action log poisoned")
        .clear();
    fixture.publish_data_ordering();
    harness.pump();
    assert_eq!(selection.snapshot().cells.active, None);
    assert_eq!(harness.active_table_cell(), None);
    harness.press_key(Key::Named(NamedKey::Enter));
    assert!(
        actions
            .lock()
            .expect("authoritative selection action log poisoned")
            .is_empty(),
        "a structural reset must not resurrect the model's stale action target",
    );
}

#[test]
fn prebound_and_live_external_active_cells_own_exactly_one_body_and_header_pin() {
    let fixture = SourceFixture::new(20, 3);
    let selection = Arc::new(TableSelectionController::new());
    selection.set_active(
        kui_table::SelectionRevisions::default(),
        TableIndex::ZERO,
        TableIndex::ZERO,
    );
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    assert_eq!(
        harness.active_table_cell(),
        Some((TableIndex::ZERO, TableIndex::ZERO)),
    );
    let initial = harness.table_diagnostics();
    assert_eq!(initial.pinned_body_cells, 1);
    assert_eq!(initial.pinned_headers, 1);

    selection.set_active(
        kui_table::SelectionRevisions::default(),
        TableIndex::new(1),
        TableIndex::new(1),
    );
    harness.pump();
    assert_eq!(
        harness.active_table_cell(),
        Some((TableIndex::new(1), TableIndex::new(1))),
    );
    let moved = harness.table_diagnostics();
    assert_eq!(moved.pinned_body_cells, 1);
    assert_eq!(moved.pinned_headers, 1);

    selection.clear();
    harness.pump();
    assert_eq!(harness.active_table_cell(), None);
    let cleared = harness.table_diagnostics();
    assert_eq!(cleared.pinned_body_cells, 0);
    assert_eq!(cleared.pinned_headers, 0);
}

#[test]
fn shared_realization_preflight_counts_prospective_active_body_and_header_pins() {
    let fixture = SourceFixture::new(1, 1);
    let data = fixture.data_source();
    let columns = fixture.column_source();
    let selection = Arc::new(TableSelectionController::new());
    selection.set_active(
        kui_table::SelectionRevisions::default(),
        TableIndex::ZERO,
        TableIndex::ZERO,
    );
    let retained = Arc::clone(&selection);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(80.0, 56.0)
        .build(move || {
            Box::new(
                Table::new(Arc::clone(&data), Arc::clone(&columns))
                    .selection_controller(Arc::clone(&retained))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .realization_budget(RealizationBudget::try_new(5).unwrap()),
            ) as Box<dyn AnyView>
        });

    harness.pump();

    assert!(
        fixture.latest_demand().is_none(),
        "the shared Table preflight must reject the frame before publishing demand when its prospective body and header pins exceed the aggregate budget",
    );
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 0);
    assert_eq!(diagnostics.pinned_headers, 0);
    harness.tab();
    assert_eq!(harness.focused(), None);
}

#[test]
fn offscreen_prebound_active_cell_is_projected_pinned_and_actionable_without_path_realization() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    selection.set_active(
        kui_table::SelectionRevisions::default(),
        TableIndex::new(999_999),
        TableIndex::new(99_999),
    );
    let actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let retained_selection = Arc::clone(&selection);
    let recorded_actions = Arc::clone(&actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded_actions = Arc::clone(&recorded_actions);
        table
            .selection_controller(Arc::clone(&retained_selection))
            .on_cell_activate(move |context| {
                recorded_actions
                    .lock()
                    .expect("offscreen active action log poisoned")
                    .push(context);
            })
    });
    harness.pump();

    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 1);
    assert_eq!(diagnostics.pinned_headers, 1);
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity + 1);
    harness.tab();
    assert_eq!(harness.focused(), Some(harness.table_element_id()));
    harness.press_key(Key::Named(NamedKey::Enter));

    assert_eq!(
        actions
            .lock()
            .expect("offscreen active action log poisoned")
            .as_slice(),
        &[CellActionContext {
            row_key: TestRowKey::new(999_999),
            column_key: TestColumnKey::new(99_999),
            display_row: TableIndex::new(999_999),
            display_column: TableIndex::new(99_999),
            modifiers: Modifiers::default(),
        }],
    );
}

#[test]
fn offscreen_active_stale_cell_adopts_rebuilt_policy_without_source_damage() {
    let fixture = SourceFixture::new(1_000, 100);
    let active = CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO);
    fixture.set_cell_state(
        active.row,
        active.col,
        TableLoadState::Stale(TestCell::new("offscreen stale cell")),
    );
    let selection = Arc::new(TableSelectionController::new());
    selection.set_active(
        kui_table::SelectionRevisions::default(),
        active.row,
        active.col,
    );
    let generation = Observable::new(0_u64);
    let observations = Arc::new(Mutex::new(Vec::new()));
    let data = fixture.data_source();
    let columns = fixture.column_source();
    let retained_selection = Arc::clone(&selection);
    let retained_generation = generation.clone();
    let retained_observations = Arc::clone(&observations);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let current_generation = ctx.read(&retained_generation);
                    let table = Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .selection_controller(Arc::clone(&retained_selection));
                    let table = if current_generation == 0 {
                        table
                    } else {
                        let observed = Arc::clone(&retained_observations);
                        table.stale_cell_builder(move |context, content| {
                            if context.display_row == active.row
                                && context.display_column == active.col
                            {
                                observed
                                    .lock()
                                    .expect("stale policy observations poisoned")
                                    .push(current_generation);
                            }
                            content
                        })
                    };
                    Box::new(table) as Box<dyn AnyView>
                })
            }))
        });
    harness.pump();
    assert!(
        observations
            .lock()
            .expect("stale policy observations poisoned")
            .is_empty(),
    );
    harness.set_table_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900), 0.0).unwrap(),
        columns: AxisPosition::new(TableIndex::new(90), 0.0).unwrap(),
    });
    harness.pump();
    assert_eq!(harness.table_diagnostics().pinned_body_cells, 1);
    assert_eq!(
        harness.table_position().rows.leading(),
        TableIndex::new(900)
    );

    generation.set(1);
    harness.pump();

    assert_eq!(
        observations
            .lock()
            .expect("stale policy observations poisoned")
            .as_slice(),
        &[1],
        "the bounded active pin must retain its stale policy refresh target",
    );
    assert_eq!(harness.table_diagnostics().pinned_body_cells, 1);
}

#[test]
fn pointer_and_arrow_navigation_move_the_single_active_pin_immediately() {
    let fixture = SourceFixture::new(20, 3);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.click_at(40.0, 44.0);
    let pressed = harness.table_diagnostics();
    assert_eq!(pressed.pinned_body_cells, 1);
    assert_eq!(pressed.pinned_headers, 1);

    harness.press_key(Key::Named(NamedKey::ArrowRight));
    assert_eq!(
        selection.snapshot().cells.active,
        Some((TableIndex::ZERO, TableIndex::new(1))),
    );
    let horizontal = harness.table_diagnostics();
    assert_eq!(horizontal.pinned_body_cells, 1);
    assert_eq!(horizontal.pinned_headers, 1);

    harness.press_key(Key::Named(NamedKey::ArrowDown));
    assert_eq!(
        selection.snapshot().cells.active,
        Some((TableIndex::new(1), TableIndex::new(1))),
    );
    let vertical = harness.table_diagnostics();
    assert_eq!(vertical.pinned_body_cells, 1);
    assert_eq!(vertical.pinned_headers, 1);
}

#[test]
fn loading_active_cell_refreshes_its_pin_identity_without_duplicate_realization() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_row_state(TableIndex::ZERO, TableLoadState::Loading);
    let selection = Arc::new(TableSelectionController::new());
    selection.set_active(
        kui_table::SelectionRevisions::default(),
        TableIndex::ZERO,
        TableIndex::ZERO,
    );
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    let before = find_grid(
        harness
            .container_mut()
            .reconciler()
            .root()
            .expect("loading active fixture has a root"),
    )
    .expect("loading active fixture has a grid")
    .realized_cells_snapshot()
    .into_iter()
    .find(|cell| cell.row == TableIndex::ZERO && cell.col == TableIndex::ZERO)
    .expect("loading active coordinate is realized");

    fixture.publish_row_state(TableIndex::ZERO, TableLoadState::Ready(TestRowKey::new(0)));
    harness.pump();

    let after_cells = find_grid(
        harness
            .container_mut()
            .reconciler()
            .root()
            .expect("ready active fixture has a root"),
    )
    .expect("ready active fixture has a grid")
    .realized_cells_snapshot();
    let at_target: Vec<_> = after_cells
        .iter()
        .filter(|cell| cell.row == TableIndex::ZERO && cell.col == TableIndex::ZERO)
        .collect();
    assert_eq!(at_target.len(), 1);
    assert_ne!(at_target[0].identity_label, before.identity_label);
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 1);
    assert_eq!(diagnostics.pinned_headers, 1);
}

#[test]
fn table_hard_extent_chains_to_nested_ancestor_and_rubber_band_remains_local() {
    let nested = SourceFixture::new(3, 3);
    let nested_data = nested.data_source();
    let nested_columns = nested.column_source();
    let mut nested_harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(320.0, 180.0)
        .build(move || {
            Box::new(
                ScrollView::vertical(
                    VStack::new((
                        Table::new(Arc::clone(&nested_data), Arc::clone(&nested_columns))
                            .physics(ScrollPhysics::disabled())
                            .scrollbar_visibility(ScrollbarVisibility::Hidden)
                            .frame_size(320.0, 120.0),
                        RectView::new().size(320.0, 400.0),
                    ))
                    .spacing(0.0),
                )
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(320.0, 180.0),
            ) as Box<dyn AnyView>
        });
    nested_harness.pump();
    assert_eq!(scroll_view_offset(&mut nested_harness).y, 0.0);
    nested_harness.scroll(0.0, -60.0, 100.0, 80.0);
    assert!(
        scroll_view_offset(&mut nested_harness).y > 0.0,
        "a Table that cannot move must leave the sample for its one ancestor branch",
    );
    assert_eq!(nested_harness.table_position().rows, AxisPosition::START,);

    let rubber = SourceFixture::new(100, 3);
    let mut rubber_harness = rubber.configured_harness(Size::new(320.0, 180.0), |table| {
        table.physics(ScrollPhysics {
            rubber_band: true,
            ..ScrollPhysics::default()
        })
    });
    rubber_harness.pump();
    rubber_harness.pan_zoom_start(100.0, 80.0);
    rubber_harness.pan_zoom_update(0.0, 28.0, 0.0, 100.0, 80.0);
    assert_ne!(
        grid_viewport(&mut rubber_harness).local_displacement.y,
        0.0,
        "the authoritative body must own trackpad rubber-band displacement",
    );
    rubber_harness.pan_zoom_end(100.0, 80.0);
}

#[test]
fn cell_action_preempts_row_action_and_preserves_stable_keys() {
    let fixture = SourceFixture::new(20, 3);
    let row_actions = Arc::new(Mutex::new(Vec::<RowActionContext<TestRowKey>>::new()));
    let cell_actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let recorded_rows = Arc::clone(&row_actions);
    let recorded_cells = Arc::clone(&cell_actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded_rows = Arc::clone(&recorded_rows);
        let recorded_cells = Arc::clone(&recorded_cells);
        table
            .on_row_activate(move |context| {
                recorded_rows
                    .lock()
                    .expect("row action log poisoned")
                    .push(context);
            })
            .on_cell_activate(move |context| {
                recorded_cells
                    .lock()
                    .expect("cell action log poisoned")
                    .push(context);
            })
    });
    harness.pump();
    harness.click_at(40.0, 44.0);

    assert!(
        row_actions
            .lock()
            .expect("row action log poisoned")
            .is_empty()
    );
    let cells = cell_actions.lock().expect("cell action log poisoned");
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0].row_key, TestRowKey::new(0));
    assert_eq!(cells[0].column_key, TestColumnKey::new(0));
    assert_eq!(cells[0].display_row.get(), 0);
    assert_eq!(cells[0].display_column.get(), 0);
}

#[test]
fn stale_real_cell_remains_actionable_while_placeholders_fail_closed() {
    let fixture = SourceFixture::new(20, 4);
    fixture.set_cell_state(
        TableIndex::ZERO,
        TableIndex::ZERO,
        TableLoadState::Stale(TestCell::new("stale cell")),
    );
    fixture.set_cell_state(
        TableIndex::ZERO,
        TableIndex::new(1),
        TableLoadState::Loading,
    );
    fixture.set_cell_state(TableIndex::ZERO, TableIndex::new(2), TableLoadState::Empty);
    fixture.set_cell_state(
        TableIndex::ZERO,
        TableIndex::new(3),
        TableLoadState::Error(TableDataError::retryable("retry cell")),
    );
    let actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let recorded = Arc::clone(&actions);
    let mut harness = fixture.configured_harness(Size::new(400.0, 180.0), move |table| {
        let recorded = Arc::clone(&recorded);
        table.on_cell_activate(move |context| {
            recorded
                .lock()
                .expect("stale action log poisoned")
                .push(context);
        })
    });
    harness.pump();

    for x in [40.0, 120.0, 200.0, 280.0] {
        harness.click_at(x, 44.0);
    }

    let actions = actions.lock().expect("stale action log poisoned");
    assert_eq!(actions.len(), 1, "only the real stale cell is actionable");
    assert_eq!(actions[0].row_key, TestRowKey::new(0));
    assert_eq!(actions[0].column_key, TestColumnKey::new(0));
    assert_eq!(actions[0].display_row, TableIndex::ZERO);
    assert_eq!(actions[0].display_column, TableIndex::ZERO);
}

#[test]
fn deepest_interactive_cell_descendant_consumes_before_table_selection_and_actions() {
    let button_presses = Arc::new(AtomicUsize::new(0));
    let pressed = Arc::clone(&button_presses);
    let data = Arc::new(SyntheticTableDataSource::<String, u64, u64>::new(
        TableIndex::new(2),
        "cell".to_owned(),
        TableIndex::get,
    ));
    let columns = Arc::new(
        SyntheticTableColumnSource::new(
            TableIndex::new(2),
            ColumnWidth::fixed(80.0).unwrap(),
            move |index| {
                let pressed = Arc::clone(&pressed);
                TableColumnDescriptor::custom(
                    index.get(),
                    format!("Column {}", index.get()),
                    ColumnWidth::fixed(80.0).unwrap(),
                    ColumnCapabilities::default(),
                    Arc::new(move |context| {
                        Box::new(TextView::new(format!(
                            "Column {}",
                            context.display_column.get()
                        ))) as Box<dyn AnyView>
                    }),
                    Arc::new(move |_| {
                        let pressed = Arc::clone(&pressed);
                        Box::new(Button::text("cell-button").on_click(move || {
                            pressed.fetch_add(1, Ordering::Relaxed);
                        })) as Box<dyn AnyView>
                    }),
                    Arc::new(|input: &String| Arc::<str>::from(input.as_str())),
                )
            },
        )
        .unwrap(),
    );
    let selection = Arc::new(TableSelectionController::<u64>::new());
    let row_actions = Arc::new(AtomicUsize::new(0));
    let cell_actions = Arc::new(AtomicUsize::new(0));
    let retained_selection = Arc::clone(&selection);
    let recorded_rows = Arc::clone(&row_actions);
    let recorded_cells = Arc::clone(&cell_actions);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(240.0, 140.0)
        .build(move || {
            let recorded_rows = Arc::clone(&recorded_rows);
            let recorded_cells = Arc::clone(&recorded_cells);
            Box::new(
                Table::new(data.clone(), columns.clone())
                    .selection_controller(Arc::clone(&retained_selection))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden)
                    .on_row_activate(move |_| {
                        recorded_rows.fetch_add(1, Ordering::Relaxed);
                    })
                    .on_cell_activate(move |_| {
                        recorded_cells.fetch_add(1, Ordering::Relaxed);
                    }),
            ) as Box<dyn AnyView>
        });
    harness.pump();
    let button = harness
        .query()
        .with_label("cell-button")
        .all()
        .into_iter()
        .filter(|handle| handle.bounds.is_some())
        .min_by(|left, right| {
            let left = left.bounds.expect("filtered button has bounds");
            let right = right.bounds.expect("filtered button has bounds");
            left.top()
                .total_cmp(&right.top())
                .then_with(|| left.left().total_cmp(&right.left()))
        })
        .expect("interactive cell descendant is realized");
    let button_id = button.id.expect("button accessibility node has identity");
    let button_bounds = button.bounds.expect("button has bounds");

    harness.mouse_down(
        MouseButton::Left,
        button_bounds.center().x,
        button_bounds.center().y,
    );
    assert_eq!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .map(|session| session.holder),
        Some(button_id),
        "the deepest interactive descendant must win cooperative session election",
    );
    harness.mouse_up(
        MouseButton::Left,
        button_bounds.center().x,
        button_bounds.center().y,
    );

    assert_eq!(button_presses.load(Ordering::Relaxed), 1);
    assert_eq!(row_actions.load(Ordering::Relaxed), 0);
    assert_eq!(cell_actions.load(Ordering::Relaxed), 0);
    let snapshot = selection.snapshot();
    assert!(snapshot.rows.is_empty());
    assert!(snapshot.cells.regions.is_empty());
    assert_eq!(snapshot.cells.active, None);
    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 0);
    assert_eq!(diagnostics.pinned_headers, 0);
}

#[test]
fn descendant_claimed_pointer_up_synchronously_cleans_the_pending_table_session() {
    let descendant_taps = Arc::new(AtomicUsize::new(0));
    let tapped = Arc::clone(&descendant_taps);
    let data = Arc::new(SyntheticTableDataSource::<String, u64, u64>::new(
        TableIndex::new(2),
        "cell".to_owned(),
        TableIndex::get,
    ));
    let columns = Arc::new(
        SyntheticTableColumnSource::new(
            TableIndex::new(2),
            ColumnWidth::fixed(80.0).unwrap(),
            move |index| {
                let tapped = Arc::clone(&tapped);
                TableColumnDescriptor::custom(
                    index.get(),
                    format!("Column {}", index.get()),
                    ColumnWidth::fixed(80.0).unwrap(),
                    ColumnCapabilities::default(),
                    Arc::new(move |context| {
                        Box::new(TextView::new(format!(
                            "Column {}",
                            context.display_column.get()
                        ))) as Box<dyn AnyView>
                    }),
                    Arc::new(move |_| {
                        let tapped = Arc::clone(&tapped);
                        Box::new(Clickable::new(TextView::new("tap-consumer")).on_click(
                            move || {
                                tapped.fetch_add(1, Ordering::Relaxed);
                            },
                        )) as Box<dyn AnyView>
                    }),
                    Arc::new(|input: &String| Arc::<str>::from(input.as_str())),
                )
            },
        )
        .unwrap(),
    );
    let selection = Arc::new(TableSelectionController::<u64>::new());
    let retained_selection = Arc::clone(&selection);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(240.0, 140.0)
        .build(move || {
            Box::new(
                Table::new(data.clone(), columns.clone())
                    .selection_controller(Arc::clone(&retained_selection))
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
            ) as Box<dyn AnyView>
        });
    harness.pump();

    harness.mouse_down(MouseButton::Left, 40.0, 44.0);
    assert!(harness.container_mut().interaction_state().has_session());
    assert_eq!(
        harness
            .container_mut()
            .interaction_state()
            .current_session()
            .map(|session| session.holder),
        Some(harness.table_element_id()),
    );
    harness.mouse_up(MouseButton::Left, 40.0, 44.0);

    assert_eq!(descendant_taps.load(Ordering::Relaxed), 1);
    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert!(selection.snapshot().cells.regions.is_empty());
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 0);
    assert_eq!(diagnostics.pinned_headers, 0);
}

#[test]
fn body_double_click_dispatches_one_stable_action_for_each_tap() {
    let fixture = SourceFixture::new(20, 3);
    let actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let recorded = Arc::clone(&actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded = Arc::clone(&recorded);
        table.on_cell_activate(move |context| {
            recorded
                .lock()
                .expect("cell action log poisoned")
                .push(context);
        })
    });
    harness.pump();

    harness.click_at(40.0, 44.0);
    harness.click_at(40.0, 44.0);

    let actions = actions.lock().expect("cell action log poisoned");
    assert_eq!(actions.len(), 2);
    assert!(actions.iter().all(|action| {
        action.row_key == TestRowKey::new(0)
            && action.column_key == TestColumnKey::new(0)
            && action.display_row == TableIndex::ZERO
            && action.display_column == TableIndex::ZERO
    }));
}

#[test]
fn host_routed_body_click_selects_one_logical_cell() {
    let fixture = SourceFixture::new(20, 3);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.click_at(40.0, 44.0);

    let snapshot = selection.snapshot();
    assert_eq!(
        snapshot.cells.active,
        Some((TableIndex::ZERO, TableIndex::ZERO)),
    );
    assert_eq!(snapshot.cells.anchor, snapshot.cells.active);
    assert_eq!(snapshot.cells.regions.region_count(), 1);
    assert_eq!(
        snapshot.cells.regions(),
        &[kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(0, 1).unwrap(),
            kui::composites::AxisRange::from_u64(0, 1).unwrap(),
        )],
    );
}

#[test]
fn ready_row_header_press_selects_the_stable_row_key() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.click_at(40.0, 72.0);

    let snapshot = selection.snapshot();
    assert!(snapshot.rows.contains_explicit(&TestRowKey::new(1)));
    assert_eq!(snapshot.rows.explicit_key_count(), 1);
    assert_eq!(snapshot.rows.interval_count(), 0);
    assert!(snapshot.cells.regions.is_empty());
}

#[test]
fn row_header_tap_never_dispatches_the_generic_cell_action() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    let row_actions = Arc::new(Mutex::new(Vec::<RowActionContext<TestRowKey>>::new()));
    let cell_actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let recorded_rows = Arc::clone(&row_actions);
    let recorded_cells = Arc::clone(&cell_actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded_rows = Arc::clone(&recorded_rows);
        let recorded_cells = Arc::clone(&recorded_cells);
        table
            .on_row_activate(move |context| {
                recorded_rows
                    .lock()
                    .expect("row-header row action log poisoned")
                    .push(context);
            })
            .on_cell_activate(move |context| {
                recorded_cells
                    .lock()
                    .expect("row-header cell action log poisoned")
                    .push(context);
            })
    });
    harness.pump();

    harness.click_at(40.0, 72.0);

    assert!(
        cell_actions
            .lock()
            .expect("row-header cell action log poisoned")
            .is_empty(),
        "row-header semantics must not leak through the generic cell callback",
    );
    assert_eq!(
        row_actions
            .lock()
            .expect("row-header row action log poisoned")
            .as_slice(),
        &[RowActionContext {
            key: TestRowKey::new(1),
            display_row: TableIndex::new(1),
            modifiers: Modifiers::default(),
        }],
    );
}

#[test]
fn unloaded_row_header_press_selects_one_revision_scoped_interval() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    fixture.set_row_state(TableIndex::new(1), TableLoadState::Loading);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.click_at(40.0, 72.0);

    let snapshot = selection.snapshot();
    assert_eq!(snapshot.rows.explicit_key_count(), 0);
    assert_eq!(snapshot.rows.interval_count(), 1);
    assert!(snapshot.rows.contains_index(0, TableIndex::new(1)),);
    assert!(snapshot.cells.regions.is_empty());
}

#[test]
fn shift_row_header_selection_extends_from_the_explicit_anchor() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 220.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.click_at(40.0, 72.0);
    click_at_with_modifiers(
        &mut harness,
        40.0,
        156.0,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );

    let rows = &selection.snapshot().rows;
    assert_eq!(rows.explicit_key_count(), 0);
    assert_eq!(rows.interval_count(), 1);
    assert!(rows.contains_index(0, TableIndex::new(1)));
    assert!(rows.contains_index(0, TableIndex::new(4)));
    assert!(!rows.contains_index(0, TableIndex::ZERO));
    assert!(!rows.contains_index(0, TableIndex::new(5)));
}

#[test]
fn shift_row_header_selection_remains_revision_scoped_when_the_target_is_unloaded() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    fixture.set_row_state(TableIndex::new(4), TableLoadState::Loading);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 220.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.click_at(40.0, 72.0);
    click_at_with_modifiers(
        &mut harness,
        40.0,
        156.0,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );

    let rows = &selection.snapshot().rows;
    assert_eq!(rows.explicit_key_count(), 0);
    assert_eq!(rows.interval_count(), 1);
    assert!(rows.contains_index(0, TableIndex::new(1)));
    assert!(rows.contains_index(0, TableIndex::new(4)));
}

#[test]
fn primary_row_header_click_toggles_stable_keys_without_enumeration() {
    let fixture = SourceFixture::new(20, 3);
    fixture.set_column_capabilities(ColumnCapabilities {
        row_header: true,
        ..ColumnCapabilities::default()
    });
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(320.0, 220.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    let primary = Modifiers {
        control: !cfg!(target_os = "macos"),
        super_key: cfg!(target_os = "macos"),
        ..Modifiers::default()
    };

    harness.click_at(40.0, 72.0);
    click_at_with_modifiers(&mut harness, 40.0, 128.0, primary);
    {
        let snapshot = selection.snapshot();
        assert!(snapshot.rows.contains_explicit(&TestRowKey::new(1)));
        assert!(snapshot.rows.contains_explicit(&TestRowKey::new(3)));
        assert_eq!(snapshot.rows.explicit_key_count(), 2);
    }
    click_at_with_modifiers(&mut harness, 40.0, 128.0, primary);
    let snapshot = selection.snapshot();
    assert!(snapshot.rows.contains_explicit(&TestRowKey::new(1)));
    assert!(!snapshot.rows.contains_explicit(&TestRowKey::new(3)));
    assert_eq!(snapshot.rows.explicit_key_count(), 1);
}

#[test]
fn body_tap_activates_the_logical_cell_latched_at_press() {
    let fixture = SourceFixture::new(20, 3);
    let selection = Arc::new(TableSelectionController::new());
    let actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let retained_selection = Arc::clone(&selection);
    let recorded_actions = Arc::clone(&actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded_actions = Arc::clone(&recorded_actions);
        table
            .selection_controller(Arc::clone(&retained_selection))
            .on_cell_activate(move |context| {
                recorded_actions
                    .lock()
                    .expect("cell action log poisoned")
                    .push(context);
            })
    });
    harness.pump();

    // The release remains within tap slop, but crosses the 80 px logical
    // column boundary. Selection and activation must still share the target
    // established by the initiating press.
    harness.mouse_down(MouseButton::Left, 79.0, 44.0);
    harness.mouse_up(MouseButton::Left, 81.0, 44.0);

    assert_eq!(
        selection.snapshot().cells.active,
        Some((TableIndex::ZERO, TableIndex::ZERO)),
    );
    let actions = actions.lock().expect("cell action log poisoned");
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].row_key, TestRowKey::new(0));
    assert_eq!(actions[0].column_key, TestColumnKey::new(0));
    assert_eq!(actions[0].display_row, TableIndex::ZERO);
    assert_eq!(actions[0].display_column, TableIndex::ZERO);
}

#[test]
fn budget_blocked_table_is_not_a_tab_stop() {
    let fixture = SourceFixture::new(10_000, 10_000);
    let mut harness = fixture.budget_harness(
        Size::new(400.0, 240.0),
        TableIndex::ZERO,
        Observable::new(1),
    );
    harness.pump();

    harness.tab();

    assert_eq!(harness.focused(), None);
}

#[test]
fn budget_blocked_table_cannot_activate_a_stale_active_cell_from_enter() {
    let fixture = SourceFixture::new(10_000, 10);
    let data = fixture.data_source();
    let columns = fixture.column_source();
    let max_frame_items = Observable::new(16_384_usize);
    let watched_budget = max_frame_items.clone();
    let actions = Arc::new(Mutex::new(Vec::<
        CellActionContext<TestRowKey, TestColumnKey>,
    >::new()));
    let recorded_actions = Arc::clone(&actions);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(400.0, 240.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let budget = RealizationBudget::try_new(ctx.read(&watched_budget))
                        .expect("test realization budget is non-zero");
                    let recorded_actions = Arc::clone(&recorded_actions);
                    Box::new(
                        Table::new(Arc::clone(&data), Arc::clone(&columns))
                            .realization_budget(budget)
                            .on_cell_activate(move |context| {
                                recorded_actions
                                    .lock()
                                    .expect("cell action log poisoned")
                                    .push(context);
                            }),
                    )
                })
            }))
        });
    harness.pump();
    harness.click_at(40.0, 44.0);
    assert_eq!(actions.lock().expect("cell action log poisoned").len(), 1);
    actions.lock().expect("cell action log poisoned").clear();

    max_frame_items.set(1);
    harness.pump();
    harness.press_key(Key::Named(NamedKey::Enter));

    assert!(
        actions.lock().expect("cell action log poisoned").is_empty(),
        "a fail-closed table must not dispatch a stale ready action",
    );
}

#[test]
fn shift_drag_selects_one_normalized_rectangle_and_survives_leave_reentry() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();

    harness.dispatch(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        x: 200.0,
        y: 100.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        harness.container_mut().interaction_state().has_session(),
        "body press owns one cooperative session",
    );
    harness.move_mouse(900.0, 900.0);
    harness.move_mouse(360.0, 240.0);
    harness.mouse_up(MouseButton::Left, 360.0, 240.0);

    let snapshot = selection.snapshot();
    assert_eq!(snapshot.cells.regions.region_count(), 1);
    assert_eq!(
        snapshot.cells.regions(),
        &[kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(2, 8).unwrap(),
            kui::composites::AxisRange::from_u64(2, 5).unwrap(),
        )],
    );
    assert_eq!(
        snapshot.cells.active,
        Some((TableIndex::new(7), TableIndex::new(4))),
    );
    assert!(!harness.container_mut().interaction_state().has_session());
}

#[test]
fn primary_shift_end_reaches_the_unbounded_logical_corner_without_realizing_the_path() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    harness.click_at(40.0, 44.0);

    harness.press_key_with(
        Key::Named(NamedKey::End),
        Modifiers {
            shift: true,
            control: !cfg!(target_os = "macos"),
            super_key: cfg!(target_os = "macos"),
            ..Modifiers::default()
        },
    );
    harness.pump();

    let snapshot = selection.snapshot();
    assert_eq!(
        snapshot.cells.active,
        Some((TableIndex::new(999_999), TableIndex::new(99_999))),
    );
    assert_eq!(snapshot.cells.regions.region_count(), 1);
    assert_eq!(
        snapshot.cells.regions(),
        &[kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(0, 1_000_000).unwrap(),
            kui::composites::AxisRange::from_u64(0, 100_000).unwrap(),
        )],
    );
    let diagnostics = harness.table_diagnostics();
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity,);
    assert!(diagnostics.source_cell_reads <= diagnostics.retained_window_cell_capacity * 2,);
}

#[test]
fn edge_drag_autoscroll_uses_one_ticker_and_stays_viewport_bounded() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    let before = harness.table_position();

    harness.mouse_down(MouseButton::Left, 200.0, 100.0);
    harness.move_mouse(360.0, 295.0);
    assert_eq!(
        harness.scheduler().registration_stats().layout,
        1,
        "one drag owns exactly one continuous autoscroll ticker",
    );
    harness.pump_n(30);

    let advanced = harness.table_position();
    assert!(advanced.rows.leading() > before.rows.leading());
    assert!(
        selection
            .snapshot()
            .cells
            .active
            .is_some_and(|(row, _)| row > TableIndex::new(7)),
    );
    let diagnostics = harness.table_diagnostics();
    assert!(diagnostics.realized_body_cells <= diagnostics.retained_window_cell_capacity,);
    harness.mouse_up(MouseButton::Left, 360.0, 295.0);
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    assert!(!harness.container_mut().interaction_state().has_session());
    let retained_active = harness.table_diagnostics();
    assert_eq!(
        retained_active.pinned_body_cells, 1,
        "pointer-up releases session-owned pins but retains the active-cell body pin",
    );
    assert_eq!(
        retained_active.pinned_headers, 1,
        "pointer-up releases session-owned pins but retains the active-cell header pin",
    );

    selection.clear();
    harness.pump();
    let cleared = harness.table_diagnostics();
    assert_eq!(cleared.pinned_body_cells, 0);
    assert_eq!(cleared.pinned_headers, 0);
}

#[test]
fn structural_source_reset_cancels_drag_session_and_ticker_without_another_pointer_event() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    harness.mouse_down(MouseButton::Left, 200.0, 100.0);
    harness.move_mouse(360.0, 295.0);
    assert!(harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 1);

    fixture.publish_data_ordering();
    harness.pump();

    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 0);
    assert_eq!(diagnostics.pinned_headers, 0);
}

#[test]
fn window_blur_synchronously_stops_selection_autoscroll_and_releases_session_ownership() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table.selection_controller(Arc::clone(&retained))
    });
    harness.pump();
    harness.mouse_down(MouseButton::Left, 200.0, 100.0);
    harness.move_mouse(360.0, 295.0);
    assert!(harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 1);

    let _ = harness.dispatch(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });

    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(
        harness.scheduler().registration_stats().layout,
        0,
        "session end must stop the single autoscroll ticker synchronously",
    );
    let retained_active = harness.table_diagnostics();
    assert_eq!(retained_active.pinned_body_cells, 1);
    assert_eq!(retained_active.pinned_headers, 1);

    // Cancellation ends transient ownership, but the selected active cell is
    // intentionally retained until focus/selection is explicitly cleared.
    selection.clear();
    harness.pump();
    let cleared = harness.table_diagnostics();
    assert_eq!(cleared.pinned_body_cells, 0);
    assert_eq!(cleared.pinned_headers, 0);
}

#[test]
fn source_replacement_externally_cancels_drag_and_invalidates_source_local_selection() {
    let first = SourceFixture::new(1_000_000, 100_000);
    let replacement = SourceFixture::new(1_000_000, 100_000);
    let first_data = first.data_source();
    let first_columns = first.column_source();
    let replacement_data = replacement.data_source();
    let replacement_columns = replacement.column_source();
    let use_replacement = Observable::new(false);
    let watched_replacement = use_replacement.clone();
    let selection = Arc::new(TableSelectionController::new());
    let retained_selection = Arc::clone(&selection);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(480.0, 300.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let (data, columns) = if ctx.read(&watched_replacement) {
                        (
                            Arc::clone(&replacement_data),
                            Arc::clone(&replacement_columns),
                        )
                    } else {
                        (Arc::clone(&first_data), Arc::clone(&first_columns))
                    };
                    Box::new(
                        Table::new(data, columns)
                            .selection_controller(Arc::clone(&retained_selection))
                            .physics(ScrollPhysics::disabled())
                            .scrollbar_visibility(ScrollbarVisibility::Hidden),
                    ) as Box<dyn AnyView>
                })
            }))
        });
    harness.pump();
    harness.mouse_down(MouseButton::Left, 200.0, 100.0);
    harness.move_mouse(360.0, 295.0);
    assert!(harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 1);
    assert!(selection.snapshot().cells.active.is_some());

    use_replacement.set(true);
    harness.pump();

    assert!(!harness.container_mut().interaction_state().has_session());
    assert_eq!(harness.scheduler().registration_stats().layout, 0);
    let snapshot = selection.snapshot();
    assert!(snapshot.rows.is_empty());
    assert!(snapshot.cells.regions.is_empty());
    assert_eq!(snapshot.cells.active, None);
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.pinned_body_cells, 0);
    assert_eq!(diagnostics.pinned_headers, 0);
}

#[test]
fn enormous_multi_region_selection_paints_only_intersecting_visible_bands() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let highlight = Color::rgba(0xf0, 0x40, 0x80, 0x77);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table
            .selection_controller(Arc::clone(&retained))
            .style(TableStyle::default().selection_highlight(highlight))
    });
    harness.pump();
    let revisions = kui_table::SelectionRevisions::default();
    let columns = kui::composites::AxisRange::from_u64(0, 100_000).unwrap();
    selection.set_cell_range(
        revisions,
        kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(0, 3).unwrap(),
            columns,
        ),
    );
    selection.add_cell_range(
        revisions,
        kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(5, 8).unwrap(),
            columns,
        ),
    );
    selection.add_cell_range(
        revisions,
        kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(500_000, 1_000_000).unwrap(),
            columns,
        ),
    );
    harness.pump();

    let quads = harness
        .snapshot()
        .rects()
        .into_iter()
        .filter(|primitive| primitive.fill == Some(Paint::Solid(highlight)))
        .count();
    assert_eq!(selection.snapshot().cells.regions.region_count(), 3);
    assert_eq!(quads, 2);
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.selection_regions, 3);
    assert_eq!(diagnostics.selection_paint_quads, 2);
}

#[test]
fn selection_crossing_frozen_boundary_paints_one_bounded_band_per_segment() {
    let fixture = SourceFixture::new(1_000_000, 100_000);
    let selection = Arc::new(TableSelectionController::new());
    let retained = Arc::clone(&selection);
    let highlight = Color::rgba(0x30, 0xd0, 0xa0, 0x77);
    let mut harness = fixture.configured_harness(Size::new(480.0, 300.0), move |table| {
        table
            .frozen_columns(TableIndex::new(2))
            .selection_controller(Arc::clone(&retained))
            .style(TableStyle::default().selection_highlight(highlight))
    });
    harness.pump();

    selection.set_cell_range(
        kui_table::SelectionRevisions::default(),
        kui::composites::CellRange::new(
            kui::composites::AxisRange::from_u64(0, 3).unwrap(),
            kui::composites::AxisRange::from_u64(0, 100_000).unwrap(),
        ),
    );
    harness.pump();

    let mut quads = harness
        .snapshot()
        .rects()
        .into_iter()
        .filter(|primitive| primitive.fill == Some(Paint::Solid(highlight)))
        .map(kui::render::RectPrimitive::cached_aabb)
        .collect::<Vec<_>>();
    quads.sort_by(|left, right| left.left().total_cmp(&right.left()));

    assert_eq!(quads.len(), 2);
    assert!(
        quads[0].right() <= 160.0,
        "the frozen band must stay clipped to the two 80 px frozen columns: {:?}",
        quads[0],
    );
    assert!(
        quads[1].left() >= 160.0,
        "the scrolling band must start on the scrolling side of the frozen split: {:?}",
        quads[1],
    );
    let diagnostics = harness.table_diagnostics();
    assert_eq!(diagnostics.selection_regions, 1);
    assert_eq!(diagnostics.selection_paint_quads, 2);
}

#[test]
fn row_action_fires_once_when_no_cell_action_is_installed() {
    let fixture = SourceFixture::new(20, 3);
    let actions = Arc::new(Mutex::new(Vec::<RowActionContext<TestRowKey>>::new()));
    let recorded = Arc::clone(&actions);
    let mut harness = fixture.configured_harness(Size::new(320.0, 180.0), move |table| {
        let recorded = Arc::clone(&recorded);
        table.on_row_activate(move |context| {
            recorded
                .lock()
                .expect("row action log poisoned")
                .push(context);
        })
    });
    harness.pump();
    harness.click_at(120.0, 72.0);

    let actions = actions.lock().expect("row action log poisoned");
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].key, TestRowKey::new(1));
    assert_eq!(actions[0].display_row.get(), 1);
}

#[test]
fn native_scrollbar_thumb_owns_one_exclusive_pointer_session() {
    let fixture = SourceFixture::new(10_000, 10);
    let mut harness = fixture.configured_harness(Size::new(400.0, 240.0), |table| {
        table.scrollbar_visibility(ScrollbarVisibility::Always)
    });
    harness.pump();
    let track = vertical_scrollbar_track(&mut harness);
    let x = track.right() - 2.0;
    let y = track.top() + 8.0;

    harness.mouse_down(MouseButton::Left, x, y);
    assert!(
        harness.container_mut().interaction_state().has_session(),
        "the native thumb press must acquire one host-owned session",
    );
    harness.mouse_up(MouseButton::Left, x, y);
    assert!(
        !harness.container_mut().interaction_state().has_session(),
        "pointer-up must release the scrollbar session",
    );
}

#[test]
fn realization_budget_failure_cancels_native_scrollbar_drag_without_delayed_fraction() {
    let fixture = SourceFixture::new(10_000, 10);
    let data = fixture.data_source();
    let columns = fixture.column_source();
    let max_frame_items = Observable::new(16_384_usize);
    let watched_budget = max_frame_items.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(400.0, 240.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let budget = RealizationBudget::try_new(ctx.read(&watched_budget))
                        .expect("test realization budget is non-zero");
                    Box::new(
                        Table::new(Arc::clone(&data), Arc::clone(&columns))
                            .physics(ScrollPhysics::disabled())
                            .scrollbar_visibility(ScrollbarVisibility::Always)
                            .realization_budget(budget),
                    )
                })
            }))
        });
    harness.pump();
    assert!(fixture.latest_demand().is_some());

    let track = vertical_scrollbar_track(&mut harness);
    let x = track.right() - 2.0;
    let thumb_y = track.top() + 8.0;
    harness.mouse_down(MouseButton::Left, x, thumb_y);
    assert!(
        harness.container_mut().interaction_state().has_session(),
        "the native thumb press must acquire one host-owned session",
    );

    max_frame_items.set(1);
    harness.pump();
    assert!(
        !harness.container_mut().interaction_state().has_session(),
        "the fail-closed ancestor must externally cancel the live scrollbar session",
    );
    assert!(
        fixture.latest_demand().is_none(),
        "the source must stop work for geometry the Table refused to realize",
    );
    let blocked_position = grid_viewport(&mut harness);

    harness.move_mouse(x, track.bottom() - 8.0);
    harness.pump();
    assert_eq!(grid_viewport(&mut harness), blocked_position);
    harness.mouse_up(MouseButton::Left, x, track.bottom() - 8.0);
    harness.pump();
    assert_eq!(
        grid_viewport(&mut harness),
        blocked_position,
        "pointer-up after external cancellation may not commit a delayed scrollbar fraction",
    );

    max_frame_items.set(16_384);
    harness.pump();
    assert!(fixture.latest_demand().is_some());
    assert_eq!(
        grid_viewport(&mut harness),
        blocked_position,
        "recovery may not replay pointer samples delivered while realization was blocked",
    );
}

fn vertical_scrollbar_track(harness: &mut kui_test::Harness) -> Rect {
    let auxiliary_ids = {
        let root = harness
            .container_mut()
            .reconciler()
            .root()
            .expect("interaction fixture has a root");
        let grid = find_grid(root).expect("Table owns an authoritative VirtualGrid");
        Element::children(grid)[grid.realized_count()..]
            .iter()
            .map(|child| child.as_ref().element_id())
            .collect::<Vec<_>>()
    };
    auxiliary_ids
        .into_iter()
        .filter_map(|id| harness.bounds_of(id))
        .find(|bounds| bounds.height() > bounds.width() * 2.0)
        .expect("overflowing Always table exposes a vertical scrollbar track")
}

fn find_grid(element: &dyn AnyElement) -> Option<&VirtualGridElement> {
    if let Some(grid) = element.as_any().downcast_ref::<VirtualGridElement>() {
        return Some(grid);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_grid(child.as_ref()))
}

fn grid_viewport(harness: &mut kui_test::Harness) -> GridViewportState {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("interaction fixture has a root");
    find_grid(root)
        .expect("interaction fixture contains a VirtualGrid")
        .viewport_state()
}

fn scroll_view_offset(harness: &mut kui_test::Harness) -> ScrollOffset {
    fn find(element: &dyn AnyElement) -> Option<&ScrollViewElement> {
        if let Some(scroll) = element.as_any().downcast_ref::<ScrollViewElement>() {
            return Some(scroll);
        }
        element
            .children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }

    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("nested interaction fixture has a root");
    find(root)
        .expect("nested interaction fixture contains a ScrollView")
        .scroll_offset()
}
