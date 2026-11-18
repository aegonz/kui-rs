//! Type-erased retained element for the source-first table.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use arc_swap::ArcSwap;
use kui::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode,
    AccessibilityRevealAlignment, AccessibilityRole, AccessibilityState, RolePayload,
};
#[cfg(test)]
use kui::component::AnyView;
use kui::component::{
    Accessible, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventInvalidation, EventOutcome, Focusable, InputEvent, LayoutCtx, Lifecycle,
    PointerGestureEvent, PointerSignalEvent, RebuildOutcome, ScrollReveal, View,
};
use kui::composites::{
    AxisExtents, AxisGeometryError, AxisMeasurement, AxisMetricUpdate, AxisPosition, AxisRange,
    AxisWindowPrediction, CellRange, CellVicinity, GridCell, GridCellIdentity, GridChangeSet,
    GridContentUpdate, GridPosition, GridViewportState, GridWindowPrediction,
    PreparedGridAxisAdoption, PreparedGridViewport, RealizationBudget, RevealAlignment,
    RowMeasurementOwnership, ScrollPhysics, ScrollbarVisibility, TableIndex, VirtualGrid,
    VirtualGridElement,
};
use kui::frame::{Activity, ControlFlow, Lane};
use kui::gesture::Gesture;
use kui::input::{CursorStyle, Key, KeyboardEvent, Modifiers, MouseButton, NamedKey};
use kui::interaction::{
    ElementId, FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use kui::layout::{BoxConstraints, EdgeInsets, Point, Rect, Size, Transform2D};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::reactive::DirtyRegistry;
use kui::render::{BoxStyle, RenderContext};
use kui::scheduler::{FrameRegistration, RedrawSignal};
use kui::state::StateStorage;
use parking_lot::{Mutex, RwLock};
use smallvec::SmallVec;

use crate::accessibility::{
    SemanticBehavior, SemanticBehaviorState, TableCellSemantics, TableCellView,
};
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use crate::diagnostics::TableDiagnosticsSnapshot;
use crate::header::{
    HeaderAccessibilityCoordinator, HeaderElement, HeaderFrame, HeaderPinOwner,
    HeaderProjectedColumn, HeaderReadyKeyOwners,
};
use crate::header_interaction::{
    HeaderDropIndicator, HeaderInteractionEffects, HeaderOperationTarget, HeaderPin, HeaderSegment,
    SelectionPointerState, TableInteraction, sort_request,
};
use crate::layout::{
    ColumnMetricView, ColumnSegmentAxes, ColumnSegmentAxesCache, ColumnSegmentMap,
    ResizePreviewGeometryKey,
};
use crate::pending::{
    ColumnPendingRoute, DataPendingRoute, PendingRouteActivation, PendingTableChanges,
    SelectionPendingRoute,
};
use crate::source::{
    ChangedColumns, ColumnChangeKind, ColumnChangeSet, ColumnLayoutSnapshot, ColumnMeasurement,
    ColumnMeasurementBatch, ColumnMeasurementOrigin, DataChangeKind, DataChangeSet,
    DemandDirection, DemandPriority, TableCellBuildContext, TableChangeSet, TableColumnDescriptor,
    TableColumnSnapshot, TableDataError, TableDataSnapshot, TableDemandLease, TableDemandWindow,
    TableErrorKind, TableKey, TableLoadState, TableRetryRequest, TableSubscription,
    TableViewportDemand,
};
use crate::table::{Table, TablePlaceholderContext, TablePlaceholderKind, TableRetryHandle};

trait ErasedTableModel: Element + EventHandler + Lifecycle + Accessible + Send + 'static {
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn retire_routes(&mut self);
    fn position(&self) -> GridPosition;
    fn set_position(&mut self, position: GridPosition) -> Result<(), AxisGeometryError>;
    fn focus_cell(&mut self, row: TableIndex, column: TableIndex);
    fn active_cell(&self) -> Option<(TableIndex, TableIndex)>;
    fn focus_behavior(&self) -> FocusBehavior;
    fn retains_pointer_session(&self) -> bool;

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn has_pending_resize_preview(&self) -> bool;

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn has_active_header_interaction(&self) -> bool;

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn diagnostics(&self) -> TableDiagnosticsSnapshot;

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn retained_header_capacity(&self) -> usize;

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn published_demand_epoch(&self) -> u64;

    #[cfg(feature = "bench-internals")]
    fn pin_published_demand_for_bench(&self) -> Option<crate::source::TableDemandPin>;

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn apply_row_measurements_for_test(
        &mut self,
        measurements: &[AxisMeasurement],
    ) -> Result<(), TableDataError>;
}

/// Stable, non-generic element identity for every source-first [`Table`].
///
/// Generic source and key types are erased once at the public view boundary.
/// The retained typed model remains concrete for every body/header operation.
pub struct TableElement {
    id: ElementId,
    model: Box<dyn ErasedTableModel>,
    mount_ctx: Option<MountContext>,
}

impl<CellInput, RowKey, ColumnKey> View for Table<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    type Element = TableElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        TableElement {
            id,
            model: Box::new(TypedTableModel::new(self, ctx, id)),
            mount_ctx: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        if let Some(model) = element
            .model
            .as_any_mut()
            .downcast_mut::<TypedTableModel<CellInput, RowKey, ColumnKey>>()
        {
            return model.update_from_view(self, ctx);
        }

        // All generic Table views intentionally share TableElement. KUI's
        // reconciler therefore cannot detect a generic switch from the outer
        // Element TypeId. Retire the old typed model explicitly and deep-mount
        // the replacement when this outer element is already live.
        ctx.cancel_pointer_session();
        element.model.retire_routes();
        ctx.unmount_trees(
            element
                .model
                .children_mut()
                .iter_mut()
                .map(ElementNode::as_element_mut),
        );
        element.model.on_unmount(&ctx.lifecycle_context());

        let mut replacement: Box<dyn ErasedTableModel> =
            Box::new(TypedTableModel::new(self, ctx, element.id));
        if let Some(retained) = element.mount_ctx.as_ref() {
            let mut mount = retained.clone();
            let previous = mount.set_current_element_id(Some(element.id));
            replacement.on_mount(&mut mount);
            mount.set_current_element_id(None);
            for child in replacement.children_mut() {
                mount.mount_tree(child.as_element_mut());
            }
            mount.set_current_element_id(previous);
        }
        element.model = replacement;
        RebuildOutcome::StructureChanged
    }
}

impl TableElement {
    pub fn set_position(&mut self, position: GridPosition) -> Result<(), AxisGeometryError> {
        self.model.set_position(position)
    }

    #[must_use]
    pub fn position(&self) -> GridPosition {
        self.model.position()
    }

    pub fn focus_cell(&mut self, row: TableIndex, column: TableIndex) {
        self.model.focus_cell(row, column);
    }

    #[must_use]
    pub fn active_cell(&self) -> Option<(TableIndex, TableIndex)> {
        self.model.active_cell()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn has_pending_resize_preview(&self) -> bool {
        self.model.has_pending_resize_preview()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn has_active_header_interaction(&self) -> bool {
        self.model.has_active_header_interaction()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn diagnostics_snapshot(&self) -> TableDiagnosticsSnapshot {
        self.model.diagnostics()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn retained_header_capacity(&self) -> usize {
        self.model.retained_header_capacity()
    }

    /// Epoch of the latest demand this Table published into its data
    /// source's demand lease, or zero before the first one.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn published_demand_epoch(&self) -> u64 {
        self.model.published_demand_epoch()
    }

    /// Pin the demand state this Table published last into its data source's
    /// demand lease, or `None` while it holds no lease.
    #[cfg(feature = "bench-internals")]
    #[must_use]
    pub fn pin_published_demand_for_bench(&self) -> Option<crate::source::TableDemandPin> {
        self.model.pin_published_demand_for_bench()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub fn apply_row_measurements_for_test(
        &mut self,
        measurements: &[AxisMeasurement],
    ) -> Result<(), TableDataError> {
        self.model.apply_row_measurements_for_test(measurements)
    }
}

impl Element for TableElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.model.layout(constraints, ctx)
    }

    fn sized_by_parent(&self) -> bool {
        self.model.sized_by_parent()
    }

    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        self.model.compute_size(constraints)
    }

    fn observes_descendant_layout(&self) -> bool {
        self.model.observes_descendant_layout()
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.model.render(ctx, size);
    }

    fn render_culled(&self, ctx: &mut RenderContext, size: Size) {
        self.model.render_culled(ctx, size);
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        self.model.children()
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        self.model.children_mut()
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        self.model.cached_child_bounds()
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        self.model.set_child_bound(index, bounds);
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        self.model.participates_in_hit_testing()
    }

    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        self.model.participates_in_passive_hover_hit_testing()
    }

    fn allows_passive_hover_descendant_hit_testing(&self) -> bool {
        self.model.allows_passive_hover_descendant_hit_testing()
    }

    fn participates_in_pointer_signals(&self) -> bool {
        self.model.participates_in_pointer_signals()
    }

    fn retains_pointer_session(&self) -> bool {
        ErasedTableModel::retains_pointer_session(self.model.as_ref())
    }

    fn occludes_pointer_signals(&self) -> bool {
        self.model.occludes_pointer_signals()
    }

    fn hit_test_transparent(&self) -> bool {
        self.model.hit_test_transparent()
    }

    fn clips_content(&self) -> bool {
        self.model.clips_content()
    }

    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<kui::input::CursorStyle> {
        self.model.cursor_style_at(local_pos, bounds)
    }

    fn cursor_style(&self) -> Option<kui::input::CursorStyle> {
        self.model.cursor_style()
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        self.model.hit_test_margin()
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.model.dirty_flags()
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        self.model.dirty_flags_mut()
    }
}

impl EventHandler for TableElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.model.on_event(event, ctx, bounds)
    }

    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, bounds: Rect) -> EventOutcome {
        self.model.on_pointer_signal(event, bounds)
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, bounds: Rect) -> EventOutcome {
        self.model.on_pointer_gesture(event, bounds)
    }

    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        bounds: Rect,
    ) -> EventOutcome {
        self.model.on_scroll_key(event, timestamp, bounds)
    }

    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal> {
        self.model
            .scroll_rect_into_view(target_bounds, viewport_bounds, timestamp)
    }

    fn on_capture(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.model.on_capture(event, ctx, bounds)
    }

    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.model.on_bubble(event, ctx, bounds)
    }

    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.model.on_gesture(gesture, ctx, bounds)
    }
}

impl Focusable for TableElement {
    fn focus_behavior(&self) -> FocusBehavior {
        self.model.focus_behavior()
    }
}

impl Lifecycle for TableElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
        self.model.on_mount(ctx);
    }

    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        self.model.on_unmount(ctx);
        self.mount_ctx = None;
    }

    fn begin_removal_transition(
        &mut self,
        transaction: kui::animation::Transaction,
        ctx: &LifecycleContext,
    ) -> bool {
        self.model.begin_removal_transition(transaction, ctx)
    }

    fn removal_transition_complete(&self, ctx: &LifecycleContext) -> bool {
        self.model.removal_transition_complete(ctx)
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.model.prune_completed_removals(ctx)
    }
}

impl Accessible for TableElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        self.model.accessibility()
    }

    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode> {
        self.model.accessibility_virtual_children(bounds)
    }

    fn is_semantic_boundary(&self) -> bool {
        self.model.is_semantic_boundary()
    }

    fn accessibility_child_hidden(&self, index: usize) -> bool {
        self.model.accessibility_child_hidden(index)
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        self.model.perform_accessibility_action(request)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CellPolicy {
    Stale,
    Placeholder,
}

struct TypedTableModel<CellInput, RowKey: TableKey, ColumnKey: TableKey>
where
    CellInput: Send + Sync + 'static,
{
    owner_id: ElementId,
    data: Arc<dyn crate::source::TableDataSource<CellInput, RowKey, ColumnKey>>,
    columns: Arc<dyn crate::source::TableColumnSource<CellInput, ColumnKey>>,
    selection: Option<Arc<crate::selection::TableSelectionController<RowKey>>>,
    config: ModelConfig<RowKey, ColumnKey>,
    intent_token_coordinator: crate::table::IntentTokenCoordinator,
    row_axis: AxisExtents,
    applied_row_height: crate::table::RowHeight,
    data_snapshot: Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
    column_snapshot: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
    active_cell: Option<(TableIndex, TableIndex)>,
    known_selection_active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>,
    header_accessibility: HeaderAccessibilityCoordinator<ColumnKey>,
    active_pin_target: Option<CellVicinity>,
    active_body_pin: Option<ActiveBodyPin>,
    active_header_pin: Option<HeaderPin<ColumnKey>>,
    row_header_anchor: Option<RowHeaderAnchor>,
    hovered_row: Option<TableIndex>,
    mount_ctx: Option<MountContext>,
    pending: Arc<PendingTableChanges<ColumnKey, RowKey>>,
    data_route: Option<DataPendingRoute<ColumnKey, RowKey>>,
    column_route: Option<ColumnPendingRoute<ColumnKey, RowKey>>,
    selection_route: Option<SelectionPendingRoute<ColumnKey, RowKey>>,
    data_subscription: Option<TableSubscription>,
    column_subscription: Option<TableSubscription>,
    selection_subscription: Option<TableSubscription>,
    demand_lease: Option<TableDemandLease<ColumnKey>>,
    last_data_sequence: u64,
    last_column_sequence: u64,
    last_selection_sequence: u64,
    applied_selection_revisions: Option<crate::selection::SelectionRevisions>,
    interaction: TableInteraction<RowKey, ColumnKey>,
    reorder_autoscroll: Option<ReorderAutoscrollState>,
    reorder_autoscroll_ticker: Option<FrameRegistration>,
    selection_autoscroll: Option<SelectionAutoscrollState>,
    selection_autoscroll_ticker: Option<FrameRegistration>,
    pending_reorder_drop_refresh: bool,
    committed_column_layout: Option<ColumnLayoutSnapshot>,
    pending_operation_metrics_relevant: bool,
    grid_revision: u64,
    force_body_reset: bool,
    presentation_error: Option<TableDataError>,
    presentation_error_recovery: PresentationErrorRecovery,
    row_projection_revision: Option<(u64, u64, u64)>,
    column_projection_revision: Option<(u64, u64, u64, u64)>,
    projected_rows: rustc_hash::FxHashMap<TableIndex, ProjectedValue<RowKey>>,
    projected_columns: rustc_hash::FxHashMap<TableIndex, ProjectedColumn<CellInput, ColumnKey>>,
    cell_policies: Arc<RwLock<rustc_hash::FxHashMap<CellVicinity, CellPolicy>>>,
    pending_policy_refresh: bool,
    frame_projection: Option<Arc<FrameProjection<CellInput, RowKey, ColumnKey>>>,
    column_axes_cache: ColumnSegmentAxesCache<ColumnKey>,
    frozen_map: ColumnSegmentMap,
    scrolling_map: ColumnSegmentMap,
    applied_frozen_axis: Option<kui::composites::AxisExtentSnapshot>,
    applied_scrolling_axis: kui::composites::AxisExtentSnapshot,
    has_frozen_children: bool,
    pending_column_measurements: Option<ColumnMeasurementBatch<ColumnKey>>,
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
    redraw_signal: Option<RedrawSignal>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    read_counters: Arc<SourceReadCounters>,
    demand_epoch: u64,
    demand_motion: TableDemandMotionTracker,
    last_demand_policy: Option<CachedDemandPolicy<ColumnKey>>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostics: TableDiagnosticsSnapshot,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    selection_render_regions: AtomicU64,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    selection_render_quads: AtomicU64,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    retired_diagnostics: RetiredTopologyDiagnostics,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    axis_query_diagnostics: Mutex<AxisQueryDiagnostics>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    published_axis_query_diagnostics: ArcSwap<PublishedAxisQueryDiagnostics>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostic_rows: rustc_hash::FxHashSet<TableIndex>,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Clone, Copy, Debug, Default)]
struct RetiredTopologyDiagnostics {
    body_mounts: u64,
    body_unmounts: u64,
    body_cell_layouts: u64,
    header_mounts: u64,
    header_unmounts: u64,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Clone, Copy)]
struct AxisQueryCheckpoint {
    lineage: u64,
    queries: u64,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Default)]
struct AxisQueryDiagnostics {
    row: Option<AxisQueryCheckpoint>,
    scrolling_column: Option<AxisQueryCheckpoint>,
    frozen_column: Option<AxisQueryCheckpoint>,
    pending_layout_row: u64,
    pending_layout_column: u64,
    layout_pending_render: bool,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Default)]
struct PublishedAxisQueryDiagnostics {
    row: u64,
    column: u64,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
fn frame_axis_query_count(
    previous: &mut Option<AxisQueryCheckpoint>,
    current: AxisQueryCheckpoint,
) -> u64 {
    let queries = previous.map_or(current.queries, |previous| {
        if previous.lineage == current.lineage {
            current
                .queries
                .checked_sub(previous.queries)
                .expect("axis range-sum query counter moved backwards")
        } else {
            current.queries
        }
    });
    *previous = Some(current);
    queries
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
impl AxisQueryDiagnostics {
    fn checkpoint(
        &mut self,
        row: &kui::composites::AxisExtentSnapshot,
        scrolling_column: &kui::composites::AxisExtentSnapshot,
        frozen_column: Option<&kui::composites::AxisExtentSnapshot>,
    ) -> (u64, u64) {
        let row = frame_axis_query_count(
            &mut self.row,
            AxisQueryCheckpoint {
                lineage: row.lineage(),
                queries: row.range_sum_query_count(),
            },
        );
        let scrolling_column = frame_axis_query_count(
            &mut self.scrolling_column,
            AxisQueryCheckpoint {
                lineage: scrolling_column.lineage(),
                queries: scrolling_column.range_sum_query_count(),
            },
        );
        let frozen_column = frozen_column.map_or(0, |axis| {
            frame_axis_query_count(
                &mut self.frozen_column,
                AxisQueryCheckpoint {
                    lineage: axis.lineage(),
                    queries: axis.range_sum_query_count(),
                },
            )
        });
        (
            row,
            scrolling_column
                .checked_add(frozen_column)
                .expect("Table column range-sum query counter exhausted"),
        )
    }

    fn publish_layout(&mut self, row: u64, column: u64) -> PublishedAxisQueryDiagnostics {
        self.pending_layout_row = row;
        self.pending_layout_column = column;
        self.layout_pending_render = true;
        PublishedAxisQueryDiagnostics { row, column }
    }

    fn publish_render(&mut self, row: u64, column: u64) -> PublishedAxisQueryDiagnostics {
        let (layout_row, layout_column) = if self.layout_pending_render {
            (self.pending_layout_row, self.pending_layout_column)
        } else {
            (0, 0)
        };
        let row = layout_row
            .checked_add(row)
            .expect("Table row range-sum query counter exhausted");
        let column = layout_column
            .checked_add(column)
            .expect("Table column range-sum query counter exhausted");
        self.layout_pending_render = false;
        self.pending_layout_row = 0;
        self.pending_layout_column = 0;
        PublishedAxisQueryDiagnostics { row, column }
    }
}

struct ModelConfig<RowKey, ColumnKey> {
    row_height: crate::table::RowHeight,
    frozen_columns: TableIndex,
    header_height: f64,
    header_body_gap: f64,
    physics: kui::composites::ScrollPhysics,
    scrollbar_visibility: kui::composites::ScrollbarVisibility,
    realization_budget: RealizationBudget,
    actions: crate::table::TableActionCoordinator<RowKey, ColumnKey>,
    placeholders: crate::table::TablePlaceholderCoordinator<RowKey, ColumnKey>,
    style: crate::table::TableStyle,
    intent_tokens:
        Arc<dyn Fn() -> Result<crate::source::IntentToken, TableDataError> + Send + Sync>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostics_probe: Option<crate::testing::TableDiagnosticsProbe>,
}

struct InitialTableTopology {
    row_axis: AxisExtents,
    children: Vec<ElementNode>,
    frozen_map: ColumnSegmentMap,
    scrolling_map: ColumnSegmentMap,
    applied_frozen_axis: Option<kui::composites::AxisExtentSnapshot>,
    applied_scrolling_axis: kui::composites::AxisExtentSnapshot,
    has_frozen_children: bool,
    initial_error: Option<TableDataError>,
}

#[derive(Clone, Copy)]
struct TableLayoutGeometry {
    constraints: BoxConstraints,
    header_height: f32,
    header_offset: f32,
    width: f32,
    height: f32,
    body_size: Size,
}

impl TableLayoutGeometry {
    fn new<RowKey, ColumnKey>(
        config: &ModelConfig<RowKey, ColumnKey>,
        constraints: BoxConstraints,
    ) -> Self {
        let header_height = config.header_height.clamp(0.0, f64::from(f32::MAX)) as f32;
        let header_offset =
            (config.header_height + config.header_body_gap).clamp(0.0, f64::from(f32::MAX)) as f32;
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            constraints.min.width
        };
        let height = if constraints.has_bounded_height() {
            constraints.max.height
        } else {
            constraints.min.height
        };
        Self {
            constraints,
            header_height,
            header_offset,
            width,
            height,
            body_size: Size::new(width.max(0.0), (height - header_offset).max(0.0)),
        }
    }
}

struct TableLayoutSources<CellInput, RowKey: TableKey, ColumnKey: TableKey>
where
    CellInput: Send + Sync + 'static,
{
    data: Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
    columns: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
    data_revisions: crate::source::DataRevisions,
    column_revisions: crate::source::ColumnRevisions,
    axes: ColumnSegmentAxes,
    split: TableIndex,
    frozen_width: f32,
    scrolling_body_size: Size,
    frozen_body_size: Size,
    replacement_row_axis: Option<AxisExtents>,
    candidate_row_axis: AxisExtents,
    candidate_rows: AxisPosition,
    candidate_columns: AxisPosition,
}

struct CapturedLayoutError {
    error: TableDataError,
    data_revisions: crate::source::DataRevisions,
    column_revisions: crate::source::ColumnRevisions,
}

struct PreparedTableAdoption {
    topology: PreparedFrozenTopology,
    scrolling: PreparedGridAxisAdoption,
    frozen: Option<PreparedGridAxisAdoption>,
    candidate_scrolling: PreparedGridViewport,
    candidate_frozen: Option<PreparedGridViewport>,
}

type TableDemandWindows = (TableDemandWindow, TableDemandWindow, TableDemandWindow);

struct TableProjectionRanges {
    rows: smallvec::SmallVec<[AxisRange; 3]>,
    columns: smallvec::SmallVec<[AxisRange; 3]>,
}

struct AdoptedTableViewports {
    scrolling: PreparedGridViewport,
    frozen: Option<PreparedGridViewport>,
    demand: TableDemandWindows,
    projection: TableProjectionRanges,
    motion: TableDemandMotion,
    motion_sample: Option<TableDemandMotionSample>,
}

const DEMAND_PREDICTION_HORIZON: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug)]
struct AxisDemandMotion {
    direction: DemandDirection,
    velocity: f64,
    prediction: AxisWindowPrediction,
}

impl Default for AxisDemandMotion {
    fn default() -> Self {
        Self {
            direction: DemandDirection::Stationary,
            velocity: 0.0,
            prediction: AxisWindowPrediction::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TableDemandMotion {
    rows: AxisDemandMotion,
    columns: AxisDemandMotion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DemandPolicyKey {
    data_source_epoch: u64,
    column_source_epoch: u64,
    data_generation: u64,
    column_content_revision: u64,
    column_order_revision: u64,
    column_schema_revision: u64,
    visible: TableDemandWindow,
    overscan: TableDemandWindow,
    predicted: TableDemandWindow,
    row_direction: DemandDirection,
    column_direction: DemandDirection,
    row_velocity_bits: u64,
    column_velocity_bits: u64,
}

struct CachedDemandPolicy<ColumnKey: TableKey> {
    key: DemandPolicyKey,
    demand: TableViewportDemand<ColumnKey>,
}

#[derive(Clone, Copy, Debug)]
struct TableDemandMotionSample {
    timestamp: Instant,
    rows: AxisPosition,
    columns: AxisPosition,
    row_lineage: u64,
    column_lineage: u64,
    row_version: u64,
    column_version: u64,
    column_schema: u64,
    data_source_epoch: u64,
    column_source_epoch: u64,
}

#[derive(Default)]
struct TableDemandMotionTracker {
    last: Option<TableDemandMotionSample>,
}

struct TableChildLayout {
    scrolling_body: Size,
    frozen_body: Option<Size>,
    scrolling_header_index: usize,
    scrolling_header: Size,
    frozen_header: Option<Size>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PresentationErrorRecovery {
    Persistent,
    AfterSuccessfulGeometry,
}

enum PreparedFrozenTopology {
    Unchanged,
    Add {
        body: ElementNode,
        header: ElementNode,
    },
    Remove,
}

struct ResolvedHeaderHit<ColumnKey: TableKey> {
    target: HeaderOperationTarget<ColumnKey>,
    local_x: f32,
    on_resize_grip: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderSessionOperation {
    Resize,
    Reorder,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderSessionEndAction {
    Commit,
    Cancel,
}

#[derive(Clone, Copy)]
struct ReorderAutoscrollState {
    cursor: Point,
    last_frame: Option<Instant>,
}

#[derive(Clone, Copy)]
struct SelectionAutoscrollState {
    cursor: Point,
    last_frame: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SelectionPaintBand {
    segment: HeaderSegment,
    rows: AxisRange,
    columns: AxisRange,
}

struct SelectionPaintSegment<'a> {
    kind: HeaderSegment,
    map: ColumnSegmentMap,
    columns: &'a kui::composites::AxisExtentSnapshot,
    grid: &'a VirtualGridElement,
    bounds: Rect,
}

struct ActiveBodyPin {
    cell: CellVicinity,
    segment: HeaderSegment,
    identity: GridCellIdentity,
    data_revisions: crate::source::DataRevisions,
    column_revisions: crate::source::ColumnRevisions,
}

#[derive(Clone, Copy)]
struct RowHeaderAnchor {
    row: TableIndex,
    revisions: crate::selection::SelectionRevisions,
}

fn checked_local_f32(value: f64) -> Option<f32> {
    (value.is_finite() && value >= f64::from(f32::MIN) && value <= f64::from(f32::MAX))
        .then_some(value as f32)
}

impl HeaderSessionEndAction {
    const fn for_reason(reason: SessionEndReason) -> Self {
        match reason {
            SessionEndReason::PointerUp => Self::Commit,
            SessionEndReason::PointerUpClaimed
            | SessionEndReason::WindowBlur
            | SessionEndReason::HandlerRequested
            | SessionEndReason::ExternalCancel => Self::Cancel,
        }
    }
}

struct HeaderPointerSession<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    operation: HeaderSessionOperation,
    origin: Point,
    moved: bool,
    marker: TableTypeMarker<CellInput, RowKey, ColumnKey>,
}

type TableTypeMarker<CellInput, RowKey, ColumnKey> =
    PhantomData<fn() -> (CellInput, RowKey, ColumnKey)>;

impl<CellInput, RowKey, ColumnKey> HeaderPointerSession<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    const DRAG_SLOP: f32 = 3.0;

    fn new(operation: HeaderSessionOperation, origin: Point) -> Self {
        Self {
            operation,
            origin,
            moved: false,
            marker: PhantomData,
        }
    }
}

impl<CellInput, RowKey, ColumnKey> SessionHandler
    for HeaderPointerSession<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        self.moved |= (cursor.x - self.origin.x).abs() > Self::DRAG_SLOP
            || (cursor.y - self.origin.y).abs() > Self::DRAG_SLOP;
        if self.operation == HeaderSessionOperation::Reorder && !self.moved {
            return;
        }
        let holder = ctx.holder_id();
        let Some((table, bounds)) = ctx.holder_mut::<TableElement>() else {
            ctx.request_end();
            return;
        };
        let Some(model) = table
            .model
            .as_any_mut()
            .downcast_mut::<TypedTableModel<CellInput, RowKey, ColumnKey>>()
        else {
            ctx.request_end();
            return;
        };
        let invalidation = model.move_header_session(self.operation, cursor, bounds);
        let ended = model.interaction.is_idle();
        if !invalidation.is_empty() {
            ctx.invalidate(invalidation);
            ctx.invalidate_layout_target(holder);
        }
        if ended {
            ctx.request_end();
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let cursor = ctx.cursor();
        self.moved |= (cursor.x - self.origin.x).abs() > Self::DRAG_SLOP
            || (cursor.y - self.origin.y).abs() > Self::DRAG_SLOP;
        let holder = ctx.holder_id();
        let Some((table, bounds)) = ctx.holder_mut::<TableElement>() else {
            return;
        };
        let Some(model) = table
            .model
            .as_any_mut()
            .downcast_mut::<TypedTableModel<CellInput, RowKey, ColumnKey>>()
        else {
            return;
        };
        let invalidation = model.end_header_session(
            self.operation,
            self.moved,
            cursor,
            bounds,
            HeaderSessionEndAction::for_reason(reason),
        );
        if !invalidation.is_empty() {
            ctx.invalidate(invalidation);
            ctx.invalidate_layout_target(holder);
        }
    }
}

/// Host-retained cooperative body session. Gesture recognition remains first
/// so descendant taps and Table double-taps keep their normal routing, while
/// this durable owner guarantees terminal cleanup and drives range updates
/// after drag slop is crossed.
struct BodyPointerSession<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    origin: Point,
    dragging: bool,
    marker: TableTypeMarker<CellInput, RowKey, ColumnKey>,
}

impl<CellInput, RowKey, ColumnKey> BodyPointerSession<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    const DRAG_SLOP: f32 = 5.0;

    fn new(origin: Point) -> Self {
        Self {
            origin,
            dragging: false,
            marker: PhantomData,
        }
    }
}

impl<CellInput, RowKey, ColumnKey> SessionHandler
    for BodyPointerSession<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        self.dragging |=
            (cursor.x - self.origin.x).hypot(cursor.y - self.origin.y) > Self::DRAG_SLOP;
        if !self.dragging {
            return;
        }
        let holder = ctx.holder_id();
        let Some((invalidation, ended)) = (|| {
            let (table, bounds) = ctx.holder_mut::<TableElement>()?;
            let model = table
                .model
                .as_any_mut()
                .downcast_mut::<TypedTableModel<CellInput, RowKey, ColumnKey>>()?;
            let invalidation = model.move_selection_session(cursor, bounds);
            Some((invalidation, !model.interaction.has_selection_interaction()))
        })() else {
            ctx.request_end();
            return;
        };
        if !invalidation.is_empty() {
            ctx.invalidate(invalidation);
        }
        if ended {
            ctx.request_end();
        }
        if invalidation.needs_layout() {
            ctx.invalidate_layout_target(holder);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let cursor = ctx.cursor();
        let holder = ctx.holder_id();
        let Some((table, bounds)) = ctx.holder_mut::<TableElement>() else {
            return;
        };
        let Some(model) = table
            .model
            .as_any_mut()
            .downcast_mut::<TypedTableModel<CellInput, RowKey, ColumnKey>>()
        else {
            return;
        };
        let mut invalidation = EventInvalidation::NONE;
        if self.dragging && reason == SessionEndReason::PointerUp {
            invalidation = invalidation.union(model.move_selection_session(cursor, bounds));
        }
        invalidation = invalidation.union(model.end_selection_session());
        if !invalidation.is_empty() {
            ctx.invalidate(invalidation);
        }
        if invalidation.needs_layout() {
            ctx.invalidate_layout_target(holder);
        }
    }
}

impl<RowKey, ColumnKey> Clone for ModelConfig<RowKey, ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            row_height: self.row_height,
            frozen_columns: self.frozen_columns,
            header_height: self.header_height,
            header_body_gap: self.header_body_gap,
            physics: self.physics,
            scrollbar_visibility: self.scrollbar_visibility,
            realization_budget: self.realization_budget,
            actions: self.actions.clone(),
            placeholders: self.placeholders.clone(),
            style: self.style,
            intent_tokens: Arc::clone(&self.intent_tokens),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics_probe: self.diagnostics_probe.clone(),
        }
    }
}

enum ProjectedValue<T> {
    Ready(T),
    Loading,
    Empty,
    Stale(T),
    Error(TableDataError),
}

impl<T: Clone> Clone for ProjectedValue<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Ready(value) => Self::Ready(value.clone()),
            Self::Loading => Self::Loading,
            Self::Empty => Self::Empty,
            Self::Stale(value) => Self::Stale(value.clone()),
            Self::Error(error) => Self::Error(error.clone()),
        }
    }
}

struct ProjectedColumn<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    key: ProjectedValue<ColumnKey>,
    descriptor: ProjectedValue<Arc<TableColumnDescriptor<CellInput, ColumnKey>>>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for ProjectedColumn<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
            descriptor: self.descriptor.clone(),
        }
    }
}

struct FrameProjection<CellInput, RowKey: TableKey, ColumnKey: TableKey>
where
    CellInput: Send + Sync + 'static,
{
    data: Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
    rows: Arc<rustc_hash::FxHashMap<TableIndex, ProjectedValue<RowKey>>>,
    columns: Arc<rustc_hash::FxHashMap<TableIndex, ProjectedColumn<CellInput, ColumnKey>>>,
    duplicate_rows: rustc_hash::FxHashSet<TableIndex>,
    duplicate_columns: rustc_hash::FxHashSet<TableIndex>,
    regions: smallvec::SmallVec<[CellRange; 3]>,
    data_revisions: crate::source::DataRevisions,
    column_revisions: crate::source::ColumnRevisions,
    selection: Option<Arc<crate::selection::TableSelectionController<RowKey>>>,
    selection_revisions: crate::selection::SelectionRevisions,
    known_active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>,
}

struct SourceRevisionCoverage {
    previous_data: crate::source::DataRevisions,
    live_data: crate::source::DataRevisions,
    previous_columns: crate::source::ColumnRevisions,
    live_columns: crate::source::ColumnRevisions,
    data_accounted: bool,
    columns_accounted: bool,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Default)]
struct SourceReadCounters {
    rows: AtomicU64,
    cells: AtomicU64,
    descriptors: AtomicU64,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
impl SourceReadCounters {
    fn note_row(&self) {
        checked_atomic_increment(&self.rows, "source row reads");
    }

    fn note_cell(&self) {
        checked_atomic_increment(&self.cells, "source cell reads");
    }

    fn note_descriptor(&self) {
        checked_atomic_increment(&self.descriptors, "source descriptor reads");
    }

    fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.rows.load(Ordering::Relaxed),
            self.cells.load(Ordering::Relaxed),
            self.descriptors.load(Ordering::Relaxed),
        )
    }
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
fn checked_atomic_increment(counter: &AtomicU64, label: &'static str) {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .unwrap_or_else(|_| panic!("Table diagnostic counter exhausted: {label}"));
}

impl<CellInput, RowKey, ColumnKey> TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn new(
        table: &Table<CellInput, RowKey, ColumnKey>,
        ctx: &mut BuildContext,
        owner_id: ElementId,
    ) -> Self {
        let data_snapshot = table.data.snapshot();
        let column_snapshot = table.columns.snapshot();
        let mut config = ModelConfig::from_table(table);
        let intent_token_coordinator =
            crate::table::IntentTokenCoordinator::new(Arc::clone(&config.intent_tokens));
        config.intent_tokens = intent_token_coordinator.callback();
        let initial = build_initial_table_topology(&config, &data_snapshot, &column_snapshot, ctx);
        let known_selection_active = Arc::new(Mutex::new(None));
        let header_accessibility =
            HeaderAccessibilityCoordinator::new(Arc::clone(&known_selection_active));
        let child_bounds = vec![Rect::ZERO; initial.children.len()];
        Self {
            owner_id,
            data: Arc::clone(&table.data),
            columns: Arc::clone(&table.columns),
            selection: table.selection.clone(),
            config,
            intent_token_coordinator,
            row_axis: initial.row_axis,
            applied_row_height: table.row_height,
            data_snapshot,
            column_snapshot,
            children: initial.children,
            child_bounds,
            dirty: DirtyFlags::needs_rebuild(),
            active_cell: None,
            known_selection_active,
            header_accessibility,
            active_pin_target: None,
            active_body_pin: None,
            active_header_pin: None,
            row_header_anchor: None,
            hovered_row: None,
            mount_ctx: None,
            pending: Arc::new(PendingTableChanges::new()),
            data_route: None,
            column_route: None,
            selection_route: None,
            data_subscription: None,
            column_subscription: None,
            selection_subscription: None,
            demand_lease: None,
            last_data_sequence: 0,
            last_column_sequence: 0,
            last_selection_sequence: 0,
            applied_selection_revisions: None,
            interaction: TableInteraction::idle(),
            reorder_autoscroll: None,
            reorder_autoscroll_ticker: None,
            selection_autoscroll: None,
            selection_autoscroll_ticker: None,
            pending_reorder_drop_refresh: false,
            committed_column_layout: None,
            pending_operation_metrics_relevant: false,
            grid_revision: 0,
            force_body_reset: true,
            presentation_error: initial.initial_error,
            presentation_error_recovery: PresentationErrorRecovery::AfterSuccessfulGeometry,
            row_projection_revision: None,
            column_projection_revision: None,
            projected_rows: rustc_hash::FxHashMap::default(),
            projected_columns: rustc_hash::FxHashMap::default(),
            cell_policies: Arc::new(RwLock::new(rustc_hash::FxHashMap::default())),
            pending_policy_refresh: false,
            frame_projection: None,
            column_axes_cache: ColumnSegmentAxesCache::default(),
            frozen_map: initial.frozen_map,
            scrolling_map: initial.scrolling_map,
            applied_frozen_axis: initial.applied_frozen_axis,
            applied_scrolling_axis: initial.applied_scrolling_axis,
            has_frozen_children: initial.has_frozen_children,
            pending_column_measurements: None,
            state_storage: ctx.state_storage().cloned(),
            dirty_registry: ctx.dirty_registry().cloned(),
            redraw_signal: ctx.redraw_signal().cloned(),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            read_counters: Arc::new(SourceReadCounters::default()),
            demand_epoch: 0,
            demand_motion: TableDemandMotionTracker::default(),
            last_demand_policy: None,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics: TableDiagnosticsSnapshot::default(),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            selection_render_regions: AtomicU64::new(0),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            selection_render_quads: AtomicU64::new(0),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            retired_diagnostics: RetiredTopologyDiagnostics::default(),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            axis_query_diagnostics: Mutex::new(AxisQueryDiagnostics::default()),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            published_axis_query_diagnostics: ArcSwap::from_pointee(
                PublishedAxisQueryDiagnostics::default(),
            ),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostic_rows: rustc_hash::FxHashSet::default(),
        }
    }

    fn update_from_view(
        &mut self,
        table: &Table<CellInput, RowKey, ColumnKey>,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let data_changed = !Arc::ptr_eq(&self.data, &table.data);
        let columns_changed = !Arc::ptr_eq(&self.columns, &table.columns);
        let selection_changed =
            !same_optional_arc(self.selection.as_ref(), table.selection.as_ref());
        let mut next_config = ModelConfig::from_table(table);
        let same_effective_inputs = self.config.same_effective_inputs(&next_config);
        let retained_policy_changed = self.config.retained_policy_changed(&next_config);
        let frozen_columns_changed = self.config.frozen_columns != next_config.frozen_columns;
        let header_geometry_changed = self.config.header_height != next_config.header_height;
        let header_style_changed = self.config.style != next_config.style;

        self.retain_runtime_coordinators(table, &mut next_config);

        if !data_changed && !columns_changed && !selection_changed && same_effective_inputs {
            self.config = next_config;
            self.dirty.clear_rebuild();
            return RebuildOutcome::NoChange;
        }

        if data_changed || columns_changed || frozen_columns_changed {
            ctx.cancel_pointer_session();
        }
        if data_changed || columns_changed || selection_changed || frozen_columns_changed {
            self.clear_active_pins();
        }
        if (data_changed || columns_changed)
            && let Some(selection) = self.selection.as_ref()
        {
            // Coordinate revisions are source-local and may restart at the
            // same numeric values on replacement. Never carry stable keys or
            // active coordinates across an unrelated source epoch.
            selection.clear();
            self.active_cell = None;
            *self.known_selection_active.lock() = None;
            self.active_pin_target = None;
            self.row_header_anchor = None;
        }

        if data_changed {
            let effects = self.interaction.cancel_all();
            let _ = self.apply_header_interaction_effects(effects);
            self.unbind_data();
            self.data = Arc::clone(&table.data);
        }
        if columns_changed {
            let effects = self.interaction.cancel_all();
            let _ = self.apply_header_interaction_effects(effects);
            self.unbind_columns();
            self.columns = Arc::clone(&table.columns);
            self.column_axes_cache.clear();
            self.committed_column_layout = None;
            self.pending_column_measurements = None;
        }
        if selection_changed {
            let effects = self.interaction.cancel_selection();
            let _ = self.apply_header_interaction_effects(effects);
            self.unbind_selection();
            self.selection = table.selection.clone();
            self.applied_selection_revisions = None;
            self.active_cell = None;
            *self.known_selection_active.lock() = None;
            self.active_pin_target = None;
        }
        if frozen_columns_changed {
            self.demand_motion.reset();
            let effects = self.interaction.cancel_all();
            let _ = self.apply_header_interaction_effects(effects);
        }
        if data_changed || columns_changed {
            self.demand_motion.reset();
            self.presentation_error = None;
            self.presentation_error_recovery = PresentationErrorRecovery::Persistent;
            if data_changed {
                // A replacement data source owns a fresh demand lease and
                // therefore a fresh demand-epoch lineage.
                self.demand_epoch = 0;
            }
        }
        self.scrolling_body_mut().set_physics(next_config.physics);
        self.scrolling_body_mut()
            .set_realization_budget(next_config.realization_budget);
        let topology_changed = self
            .scrolling_body_mut()
            .set_scrollbar_visibility(next_config.scrollbar_visibility, ctx);
        if let Some(frozen) = self.frozen_body_mut() {
            frozen.set_realization_budget(next_config.realization_budget);
            frozen.set_physics(ScrollPhysics::disabled());
            frozen.set_scroll_input_enabled(false);
            let _ = frozen.set_scrollbar_visibility(ScrollbarVisibility::Hidden, ctx);
        }
        if header_geometry_changed {
            let height = next_config.header_height as f32;
            if let Err(error) = self.scrolling_header_mut().set_height(height) {
                self.surface_persistent_error(error);
            }
            if let Some(header) = self.frozen_header_mut()
                && let Err(error) = header.set_height(height)
            {
                self.surface_persistent_error(error);
            }
        }
        if header_style_changed {
            self.scrolling_header_mut().set_style(next_config.style);
            if let Some(header) = self.frozen_header_mut() {
                header.set_style(next_config.style);
            }
        }
        self.state_storage = ctx.state_storage().cloned();
        self.dirty_registry = ctx.dirty_registry().cloned();
        self.redraw_signal = ctx.redraw_signal().cloned();
        self.config = next_config;
        self.pending_policy_refresh |= retained_policy_changed;
        self.force_body_reset |= frozen_columns_changed;
        if retained_policy_changed {
            self.dirty.mark_layout();
        }
        self.rebind_changed_inputs(data_changed, columns_changed, selection_changed);
        self.dirty.clear_rebuild();
        if topology_changed {
            RebuildOutcome::StructureChanged
        } else {
            RebuildOutcome::ContentChanged
        }
    }

    fn retain_runtime_coordinators(
        &self,
        table: &Table<CellInput, RowKey, ColumnKey>,
        next_config: &mut ModelConfig<RowKey, ColumnKey>,
    ) {
        let retained_placeholders = self.config.placeholders.clone();
        retained_placeholders.replace_from(&next_config.placeholders);
        next_config.placeholders = retained_placeholders;
        let retained_actions = self.config.actions.clone();
        retained_actions.replace(table.actions.clone());
        next_config.actions = retained_actions;
        self.intent_token_coordinator
            .replace(Arc::clone(&next_config.intent_tokens));
        next_config.intent_tokens = self.intent_token_coordinator.callback();
    }

    fn rebind_changed_inputs(
        &mut self,
        data_changed: bool,
        columns_changed: bool,
        selection_changed: bool,
    ) {
        let Some(mount) = self.mount_ctx.clone() else {
            return;
        };
        if data_changed && let Err(error) = self.bind_data(&mount) {
            self.surface_persistent_error(error);
        }
        if columns_changed && let Err(error) = self.bind_columns(&mount) {
            self.surface_persistent_error(error);
        }
        if selection_changed && let Err(error) = self.bind_selection(&mount) {
            self.surface_persistent_error(error);
        }
        if data_changed || columns_changed || selection_changed {
            self.force_body_reset |= data_changed || columns_changed;
            if data_changed || columns_changed {
                let data = Arc::clone(&self.data_snapshot);
                let columns = Arc::clone(&self.column_snapshot);
                self.reconcile_selection_revisions(&data, &columns);
            }
        }
    }

    fn surface_error(&mut self, error: TableDataError, recovery: PresentationErrorRecovery) {
        if error.kind == TableErrorKind::BudgetExceeded {
            self.enter_budget_fail_closed();
            self.presentation_error = Some(error);
            self.presentation_error_recovery = recovery;
            self.force_body_reset = true;
            return;
        }
        self.stop_reorder_autoscroll();
        if self.presentation_error.is_some()
            && self.presentation_error_recovery == PresentationErrorRecovery::Persistent
            && recovery == PresentationErrorRecovery::AfterSuccessfulGeometry
        {
            return;
        }
        if self.presentation_error.as_ref() == Some(&error)
            && self.presentation_error_recovery == recovery
        {
            return;
        }
        self.presentation_error = Some(error);
        self.presentation_error_recovery = recovery;
        self.force_body_reset = true;
    }

    fn enter_budget_fail_closed(&mut self) {
        let effects = self.interaction.cancel_all();
        let _ = self.apply_header_interaction_effects(effects);
        self.stop_reorder_autoscroll();
        self.pending_reorder_drop_refresh = false;
        self.clear_active_pins();
        self.scrolling_body_mut().suspend_realization();
        if let Some(frozen) = self.frozen_body_mut() {
            frozen.suspend_realization();
        }
        self.scrolling_header_mut().clear_pins();
        self.scrolling_header_mut().set_drop_indicator(None);
        if let Some(header) = self.frozen_header_mut() {
            header.clear_pins();
            header.set_drop_indicator(None);
        }
        if let Some(lease) = self.demand_lease.as_ref() {
            let _ = lease.suspend();
        }
        self.frame_projection = None;
        self.projected_rows.clear();
        self.projected_columns.clear();
        self.cell_policies.write().clear();
        self.pending_column_measurements = None;
        self.hovered_row = None;
        self.child_bounds.fill(Rect::ZERO);
        self.demand_motion.reset();
    }

    fn budget_blocked(&self) -> bool {
        self.presentation_error
            .as_ref()
            .is_some_and(|error| error.kind == TableErrorKind::BudgetExceeded)
    }

    fn surface_persistent_error(&mut self, error: TableDataError) {
        self.surface_error(error, PresentationErrorRecovery::Persistent);
    }

    fn surface_snapshot_error(
        &mut self,
        error: TableDataError,
        _data: crate::source::DataRevisions,
        _columns: crate::source::ColumnRevisions,
    ) {
        self.surface_error(error, PresentationErrorRecovery::AfterSuccessfulGeometry);
    }

    fn clear_recovered_geometry_error(&mut self) {
        if self.presentation_error.is_some()
            && self.presentation_error_recovery
                == PresentationErrorRecovery::AfterSuccessfulGeometry
        {
            self.presentation_error = None;
            self.presentation_error_recovery = PresentationErrorRecovery::Persistent;
            self.force_body_reset = true;
        }
    }

    fn schedule_error_presentation(&self) {
        if let Some(registry) = self
            .mount_ctx
            .as_ref()
            .and_then(MountContext::dirty_registry)
        {
            registry.record_layout_changed(self.owner_id);
            registry.mark_dirty_with_kind(self.owner_id, kui::component::DirtyKind::Paint);
        }
    }

    fn bind_data(&mut self, ctx: &MountContext) -> Result<(), TableDataError> {
        let Some(registry) = ctx.dirty_registry() else {
            return Ok(());
        };
        let activation = PendingRouteActivation::new(
            self.pending
                .activate_data(Arc::downgrade(registry), self.owner_id)?,
        );
        debug_assert_eq!(self.pending.active_data_epoch(), activation.route().epoch());
        let callback_route = activation.route().clone();
        let (snapshot, subscription) = self
            .data
            .subscribe_and_snapshot(Arc::new(move |change| match change {
                TableChangeSet::Data(change) => {
                    let _ = callback_route.enqueue(change);
                }
                TableChangeSet::Columns(_) => {
                    let _ = callback_route.enqueue_error(TableDataError::invalid(
                        "data source binding published a column-domain change",
                    ));
                }
            }))?
            .into_parts();
        let demand = self.data.open_demand();
        self.data_snapshot = snapshot;
        self.last_data_sequence = 0;
        self.data_subscription = Some(subscription);
        self.demand_lease = Some(demand);
        self.data_route = Some(activation.commit());
        Ok(())
    }

    fn bind_columns(&mut self, ctx: &MountContext) -> Result<(), TableDataError> {
        let Some(registry) = ctx.dirty_registry() else {
            return Ok(());
        };
        let activation = PendingRouteActivation::new(
            self.pending
                .activate_columns(Arc::downgrade(registry), self.owner_id)?,
        );
        debug_assert_eq!(
            self.pending.active_column_epoch(),
            activation.route().epoch()
        );
        let callback_route = activation.route().clone();
        let (snapshot, subscription) = self
            .columns
            .subscribe_and_snapshot(Arc::new(move |change| match change {
                TableChangeSet::Columns(change) => {
                    let _ = callback_route.enqueue(change);
                }
                TableChangeSet::Data(_) => {
                    let _ = callback_route.enqueue_error(TableDataError::invalid(
                        "column source binding published a data-domain change",
                    ));
                }
            }))?
            .into_parts();
        self.column_snapshot = snapshot;
        self.last_column_sequence = 0;
        self.column_subscription = Some(subscription);
        self.column_route = Some(activation.commit());
        Ok(())
    }

    fn bind_selection(&mut self, ctx: &MountContext) -> Result<(), TableDataError> {
        let Some(selection) = self.selection.as_ref().map(Arc::clone) else {
            return Ok(());
        };
        let Some(registry) = ctx.dirty_registry() else {
            return Ok(());
        };
        let activation =
            PendingRouteActivation::new(self.pending.activate_selection_with_known_active(
                Arc::downgrade(registry),
                self.owner_id,
                Arc::clone(&self.known_selection_active),
            )?);
        debug_assert_eq!(
            self.pending.active_selection_epoch(),
            activation.route().epoch()
        );
        let callback_route = activation.route().clone();
        let (snapshot, subscription) = selection
            .subscribe_and_snapshot(Arc::new(move |change| {
                let _ = callback_route.enqueue(change);
            }))?
            .into_parts();
        self.active_cell = snapshot.cells.active;
        *self.known_selection_active.lock() = self.active_cell;
        self.active_pin_target = self
            .active_cell
            .map(|(row, col)| CellVicinity::new(row, col));
        self.last_selection_sequence = 0;
        self.selection_subscription = Some(subscription);
        self.selection_route = Some(activation.commit());
        Ok(())
    }

    fn unbind_data(&mut self) {
        if let Some(route) = self.data_route.take() {
            let _ = self.pending.invalidate_data(route.epoch());
        }
        self.data_subscription = None;
        self.demand_lease = None;
        self.last_demand_policy = None;
        self.projected_rows.clear();
        self.row_projection_revision = None;
        self.frame_projection = None;
    }

    fn unbind_columns(&mut self) {
        if let Some(route) = self.column_route.take() {
            let _ = self.pending.invalidate_columns(route.epoch());
        }
        self.column_subscription = None;
        self.last_demand_policy = None;
        self.projected_columns.clear();
        self.column_projection_revision = None;
        self.frame_projection = None;
    }

    fn unbind_selection(&mut self) {
        if let Some(route) = self.selection_route.take() {
            let _ = self.pending.invalidate_selection(route.epoch());
        }
        self.selection_subscription = None;
    }

    fn retire_all_routes(&mut self) {
        let data_epoch = self.data_route.take().map_or(0, |route| route.epoch());
        let column_epoch = self.column_route.take().map_or(0, |route| route.epoch());
        let selection_epoch = self.selection_route.take().map_or(0, |route| route.epoch());
        self.pending
            .retire_all(data_epoch, column_epoch, selection_epoch);
        self.data_subscription = None;
        self.column_subscription = None;
        self.selection_subscription = None;
        self.demand_lease = None;
        self.last_demand_policy = None;
    }

    fn invalidate_row_projection(&mut self, kind: &DataChangeKind<ColumnKey>) {
        match kind {
            DataChangeKind::Cells { rows: ranges, .. } | DataChangeKind::Rows(ranges) => self
                .projected_rows
                .retain(|index, _| !ranges.iter().any(|range| range.contains(*index))),
            DataChangeKind::Dimensions
            | DataChangeKind::Ordering
            | DataChangeKind::Universe
            | DataChangeKind::Reset => {
                self.projected_rows.clear();
                self.row_projection_revision = None;
            }
        }
    }

    fn invalidate_column_projection(&mut self, kind: &ColumnChangeKind) {
        match kind {
            ColumnChangeKind::Descriptors(ranges) | ColumnChangeKind::Metrics(ranges) => self
                .projected_columns
                .retain(|index, _| !ranges.iter().any(|range| range.contains(*index))),
            ColumnChangeKind::Dimensions
            | ColumnChangeKind::Order
            | ColumnChangeKind::Schema
            | ColumnChangeKind::Reset => {
                self.projected_columns.clear();
                self.column_projection_revision = None;
            }
        }
    }

    fn take_policy_refresh_changes(&mut self) -> GridChangeSet {
        if !std::mem::take(&mut self.pending_policy_refresh) {
            return GridChangeSet::none();
        }
        let mut cells = self
            .cell_policies
            .read()
            .keys()
            .copied()
            .collect::<Vec<_>>();
        cells.sort_unstable_by_key(|cell| (cell.row, cell.col));
        let mut changes = GridChangeSet::none();
        for cell in cells {
            let row_end = cell
                .row
                .checked_add(1)
                .expect("a retained row coordinate has a representable successor");
            let column_end = cell
                .col
                .checked_add(1)
                .expect("a retained column coordinate has a representable successor");
            let range = CellRange::new(
                AxisRange::new(cell.row, row_end)
                    .expect("a retained row coordinate forms a valid range"),
                AxisRange::new(cell.col, column_end)
                    .expect("a retained column coordinate forms a valid range"),
            );
            changes.coalesce(&GridChangeSet::from_range(range), usize::MAX);
        }
        changes
    }

    /// Reconcile a snapshot stored before its callback reaches the inbox.
    ///
    /// If captured live revisions are neither retained nor exactly represented
    /// by the latest queued change, targeted damage is unknowable. Reset only
    /// the retained window instead of mixing old nodes with live data.
    fn reconcile_unaccounted_source_adoption(
        &mut self,
        data: &Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
        columns: &Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
        coverage: SourceRevisionCoverage,
    ) -> bool {
        let mut reset = false;
        if !coverage.data_accounted {
            self.projected_rows.clear();
            self.row_projection_revision = None;
            if coverage.previous_data.ordering != coverage.live_data.ordering
                || coverage.previous_data.universe != coverage.live_data.universe
            {
                self.reconcile_selection_revisions(data, columns);
            }
            reset = true;
        }
        if !coverage.columns_accounted {
            self.projected_columns.clear();
            self.column_projection_revision = None;
            self.pending_column_measurements = None;
            if coverage.previous_columns.order != coverage.live_columns.order
                || coverage.previous_columns.schema != coverage.live_columns.schema
            {
                let effects = self.interaction.cancel_all();
                let invalidation = self.apply_header_interaction_effects(effects);
                if !invalidation.is_empty() {
                    self.schedule_error_presentation();
                }
                self.reconcile_selection_revisions(data, columns);
            }
            reset = true;
        }
        reset
    }

    fn drain_source_changes(
        &mut self,
        data: &Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
        columns: &Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
        previously_applied_data: crate::source::DataRevisions,
        previously_applied_columns: crate::source::ColumnRevisions,
    ) -> Option<kui::composites::GridChangeSet> {
        let mut grid_changes = kui::composites::GridChangeSet::none();
        let mut changed = false;
        let mut coverage = SourceRevisionCoverage {
            previous_data: previously_applied_data,
            live_data: data.revisions(),
            previous_columns: previously_applied_columns,
            live_columns: columns.revisions(),
            data_accounted: previously_applied_data == data.revisions(),
            columns_accounted: previously_applied_columns == columns.revisions(),
        };

        if let Some(routed) = self.pending.drain_data() {
            coverage.data_accounted |= routed.change().revisions == coverage.live_data;
            let routed_epoch = routed.epoch();
            if revisions_after_data(routed.change(), coverage.live_data) {
                if let Some(route) = &self.data_route {
                    debug_assert_eq!(routed_epoch, route.epoch());
                    let _ = route.defer(routed);
                }
            } else {
                let change = routed.into_change();
                if change.sequence > self.last_data_sequence {
                    self.invalidate_row_projection(&change.kind);
                    let regions = self
                        .frame_projection
                        .as_ref()
                        .map_or(&[][..], |frame| frame.regions.as_slice());
                    let update = translate_data_change(&change, columns.as_ref(), regions);
                    note_reconciled_cells(self, &update);
                    grid_changes.coalesce(&update, 16);
                    changed = true;
                    self.last_data_sequence = change.sequence;
                    if data_change_is_structural(&change.kind) {
                        let effects = self.interaction.cancel_selection();
                        let invalidation = self.apply_header_interaction_effects(effects);
                        if !invalidation.is_empty() {
                            self.schedule_error_presentation();
                        }
                        self.reconcile_selection_revisions(data, columns);
                    }
                }
            }
        }

        if let Some(routed) = self.pending.drain_columns() {
            coverage.columns_accounted |= routed.change().revisions == coverage.live_columns;
            let routed_epoch = routed.epoch();
            if revisions_after_columns(routed.change(), coverage.live_columns) {
                if let Some(route) = &self.column_route {
                    debug_assert_eq!(routed_epoch, route.epoch());
                    let _ = route.defer(routed);
                }
            } else {
                let change = routed.into_change();
                if change.sequence > self.last_column_sequence {
                    if let Some(preview) = self.interaction.resize_preview()
                        && change
                            .metric_damage
                            .as_ref()
                            .is_some_and(|damage| damage.affects(&preview.key))
                    {
                        self.pending_operation_metrics_relevant = true;
                        // The immutable snapshot was already captured for this
                        // frame. Schedule one attributed follow-up layout so
                        // the relevant acknowledgement clears the preview
                        // against that exact snapshot, never a mixed pair.
                        self.schedule_error_presentation();
                    }
                    self.invalidate_column_projection(&change.kind);
                    let regions = self
                        .frame_projection
                        .as_ref()
                        .map_or(&[][..], |frame| frame.regions.as_slice());
                    let update = translate_column_change(&change, regions);
                    note_reconciled_cells(self, &update);
                    grid_changes.coalesce(&update, 16);
                    changed = true;
                    self.last_column_sequence = change.sequence;
                    if column_change_is_structural(&change.kind) {
                        self.pending_column_measurements = None;
                        let effects = if matches!(
                            &change.kind,
                            ColumnChangeKind::Dimensions
                                | ColumnChangeKind::Schema
                                | ColumnChangeKind::Reset
                        ) {
                            self.interaction.cancel_all()
                        } else {
                            self.interaction.cancel_selection()
                        };
                        let invalidation = self.apply_header_interaction_effects(effects);
                        if !invalidation.is_empty() {
                            self.schedule_error_presentation();
                        }
                        self.reconcile_selection_revisions(data, columns);
                    }
                }
            }
        }

        if self.reconcile_unaccounted_source_adoption(data, columns, coverage) {
            grid_changes = kui::composites::GridChangeSet::reset();
            note_reconciled_cells(self, &grid_changes);
            changed = true;
        }

        self.drain_selection_change();

        let policy_changes = self.take_policy_refresh_changes();
        if !policy_changes.ranges().is_empty() {
            note_reconciled_cells(self, &policy_changes);
            grid_changes.coalesce(&policy_changes, usize::MAX);
            changed = true;
        }

        if self.force_body_reset {
            grid_changes = kui::composites::GridChangeSet::reset();
            changed = true;
            self.force_body_reset = false;
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            checked_increment(
                &mut self.diagnostics.full_window_resets,
                "full window resets",
            );
        }

        changed.then_some(grid_changes)
    }

    fn drain_selection_change(&mut self) {
        if let Some(routed) = self.pending.drain_selection()
            && routed.change().sequence > self.last_selection_sequence
        {
            self.active_cell = routed.change().snapshot.cells.active;
            *self.known_selection_active.lock() = self.active_cell;
            self.last_selection_sequence = routed.change().sequence;
        }
    }

    fn reconcile_selection_revisions(
        &mut self,
        data: &Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
        columns: &Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
    ) {
        let revisions = crate::selection::SelectionRevisions {
            data_ordering: data.revisions().ordering,
            data_universe: data.revisions().universe,
            column_order: columns.revisions().order,
            column_schema: columns.revisions().schema,
        };
        if self
            .row_header_anchor
            .is_some_and(|anchor| anchor.revisions != revisions)
        {
            self.row_header_anchor = None;
        }
        if self.applied_selection_revisions == Some(revisions) {
            return;
        }
        if let Some(selection) = &self.selection {
            selection.reconcile_revisions(revisions);
            self.active_cell = selection.snapshot().cells.active;
            *self.known_selection_active.lock() = self.active_cell;
            self.active_pin_target = self
                .active_cell
                .map(|(row, col)| CellVicinity::new(row, col));
        }
        self.applied_selection_revisions = Some(revisions);
    }

    fn synchronize_bound_selection_active(
        &mut self,
        revisions: crate::selection::SelectionRevisions,
    ) {
        let Some(selection) = self.selection.as_ref() else {
            return;
        };
        let snapshot = selection.snapshot();
        let active = (snapshot.cells.revisions == revisions)
            .then_some(snapshot.cells.active)
            .flatten();
        let target = active.map(|(row, col)| CellVicinity::new(row, col));
        if self.active_pin_target != target {
            self.clear_active_pins();
        }
        self.active_cell = active;
        *self.known_selection_active.lock() = active;
        self.active_pin_target = target;
    }

    fn prepare_frame_projection(
        &mut self,
        data: Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
        columns: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
        row_ranges: &[AxisRange],
        column_ranges: &[AxisRange],
        regions: &[CellRange],
    ) -> Arc<FrameProjection<CellInput, RowKey, ColumnKey>> {
        let data_revisions = data.revisions();
        let row_revision = (
            self.pending.active_data_epoch(),
            data_revisions.ordering,
            data_revisions.universe,
        );
        if self.row_projection_revision != Some(row_revision) {
            self.projected_rows.clear();
            self.row_projection_revision = Some(row_revision);
        }
        self.projected_rows
            .retain(|index, _| row_ranges.iter().any(|range| range.contains(*index)));
        for range in row_ranges {
            let mut row = range.start();
            while row < range.end_exclusive() {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.projected_rows.entry(row)
                {
                    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                    self.read_counters.note_row();
                    entry.insert(project_source_value(data.row_key(row)));
                }
                row = row
                    .checked_add(1)
                    .expect("prepared row window is representable");
            }
        }

        let column_revisions = columns.revisions();
        let descriptor_revision = (
            self.pending.active_column_epoch(),
            column_revisions.content,
            column_revisions.order,
            column_revisions.schema,
        );
        if self.column_projection_revision != Some(descriptor_revision) {
            self.projected_columns.clear();
            self.column_projection_revision = Some(descriptor_revision);
        }
        self.projected_columns
            .retain(|index, _| column_ranges.iter().any(|range| range.contains(*index)));
        for range in column_ranges {
            let mut column = range.start();
            while column < range.end_exclusive() {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.projected_columns.entry(column)
                {
                    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                    self.read_counters.note_descriptor();
                    let key = project_source_value(columns.column_key(column));
                    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                    self.read_counters.note_descriptor();
                    let descriptor = project_source_value(columns.descriptor(column));
                    entry.insert(ProjectedColumn { key, descriptor });
                }
                column = column
                    .checked_add(1)
                    .expect("prepared column window is representable");
            }
        }

        let active_pin_target = self.active_pin_target;
        self.cell_policies.write().retain(|cell, _| {
            Some(*cell) == active_pin_target
                || regions.iter().any(|region| {
                    region.rows.contains(cell.row) && region.columns.contains(cell.col)
                })
        });

        let duplicate_rows = duplicate_ready_indices(&self.projected_rows, row_ranges);
        let duplicate_columns = duplicate_column_indices(&self.projected_columns, column_ranges);
        let frame = Arc::new(FrameProjection {
            data,
            rows: Arc::new(self.projected_rows.clone()),
            columns: Arc::new(self.projected_columns.clone()),
            duplicate_rows,
            duplicate_columns,
            regions: regions.iter().copied().collect(),
            data_revisions,
            column_revisions,
            selection: self.selection.clone(),
            selection_revisions: self.selection_revisions(),
            known_active: Arc::clone(&self.known_selection_active),
        });
        self.frame_projection = Some(Arc::clone(&frame));
        frame
    }

    fn publish_demand(
        &mut self,
        data: &Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
        visible: TableDemandWindow,
        overscan: TableDemandWindow,
        predicted: TableDemandWindow,
        motion: TableDemandMotion,
        frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
    ) -> Result<(), TableDataError> {
        if self.demand_lease.is_none() || self.data_route.is_none() {
            return Ok(());
        }
        let next_epoch = next_demand_epoch(self.demand_epoch)?;
        let column_revisions = frame.column_revisions;
        let policy_key = DemandPolicyKey {
            data_source_epoch: self.pending.active_data_epoch(),
            column_source_epoch: self.pending.active_column_epoch(),
            data_generation: data.demand_generation(),
            column_content_revision: column_revisions.content,
            column_order_revision: column_revisions.order,
            column_schema_revision: column_revisions.schema,
            visible: visible.clone(),
            overscan: overscan.clone(),
            predicted: predicted.clone(),
            row_direction: motion.rows.direction,
            column_direction: motion.columns.direction,
            row_velocity_bits: motion.rows.velocity.to_bits(),
            column_velocity_bits: motion.columns.velocity.to_bits(),
        };
        let demand = if let Some(cached) = self
            .last_demand_policy
            .as_ref()
            .filter(|cached| cached.key == policy_key)
        {
            cached.demand.with_epoch(next_epoch)?
        } else {
            let column_keys = demand_column_keys(frame, predicted.regions())?;
            TableViewportDemand::new(
                next_epoch,
                policy_key.data_generation,
                visible,
                overscan,
                predicted,
                column_keys,
            )?
            .with_motion(
                motion.rows.direction,
                motion.rows.velocity,
                motion.columns.direction,
                motion.columns.velocity,
            )?
        };
        if let Some(lease) = self.demand_lease.as_ref() {
            lease.publish(demand.clone())?;
        }
        self.last_demand_policy = Some(CachedDemandPolicy {
            key: policy_key,
            demand,
        });
        self.demand_epoch = next_epoch;
        Ok(())
    }

    fn replace_body_revision_lineage(&mut self, ctx: &mut LayoutCtx) -> Result<(), TableDataError> {
        let scrolling_replacement = self
            .scrolling_body()
            .fresh_content_lineage_replacement()
            .map_err(|error| {
                TableDataError::invalid(format!(
                    "failed to replace exhausted scrolling Table body revision lineage: {error}"
                ))
            })?;
        let frozen_replacement = self
            .frozen_body()
            .map(VirtualGridElement::fresh_content_lineage_replacement)
            .transpose()
            .map_err(|error| {
                TableDataError::invalid(format!(
                    "failed to replace exhausted frozen Table body revision lineage: {error}"
                ))
            })?;

        // Both replacements are validated before either retained child is
        // swapped, so exhaustion never exposes a mixed content lineage.
        let mut old_scrolling = std::mem::replace(
            &mut self.children[0],
            ElementNode::new(scrolling_replacement),
        );
        ctx.unmount_tree(old_scrolling.as_element_mut());
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.fold_retired_grid_diagnostics(
            old_scrolling
                .as_element()
                .as_any()
                .downcast_ref::<VirtualGridElement>()
                .expect("retired scrolling body remains a VirtualGridElement")
                .diagnostics_snapshot(),
        );
        if let (Some(index), Some(replacement)) = (self.frozen_body_index(), frozen_replacement) {
            let mut old_frozen =
                std::mem::replace(&mut self.children[index], ElementNode::new(replacement));
            ctx.unmount_tree(old_frozen.as_element_mut());
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            self.fold_retired_grid_diagnostics(
                old_frozen
                    .as_element()
                    .as_any()
                    .downcast_ref::<VirtualGridElement>()
                    .expect("retired frozen body remains a VirtualGridElement")
                    .diagnostics_snapshot(),
            );
        }
        if let Some(mut mount) = self.mount_ctx.clone() {
            mount.mount_tree(self.children[0].as_element_mut());
            if let Some(index) = self.frozen_body_index() {
                mount.mount_tree(self.children[index].as_element_mut());
            }
        }
        self.grid_revision = 0;
        Ok(())
    }

    fn apply_body_content_update(
        &mut self,
        changes: GridChangeSet,
        ctx: &mut LayoutCtx,
    ) -> Result<(), TableDataError> {
        let (next_revision, changes) = match self.grid_revision.checked_add(1) {
            Some(revision) if revision != 0 => (revision, changes),
            _ => {
                self.replace_body_revision_lineage(ctx)?;
                (1, GridChangeSet::reset())
            }
        };
        let scrolling_changes = segment_change_set(&changes, self.scrolling_map)?;
        let frozen_changes = self
            .has_frozen_children
            .then(|| segment_change_set(&changes, self.frozen_map))
            .transpose()?;
        self.scrolling_body_mut()
            .apply_content_update(GridContentUpdate::new(next_revision, scrolling_changes))
            .map_err(|error| {
                TableDataError::invalid(format!(
                    "invalid scrolling Table body content update: {error}"
                ))
            })?;
        if let Some(changes) = frozen_changes {
            self.frozen_body_mut()
                .expect("frozen change projection requires a frozen body")
                .apply_content_update(GridContentUpdate::new(next_revision, changes))
                .map_err(|error| {
                    TableDataError::invalid(format!(
                        "invalid frozen Table body content update: {error}"
                    ))
                })?;
        }
        self.grid_revision = next_revision;
        Ok(())
    }

    fn layout_error_presentation(
        &mut self,
        constraints: BoxConstraints,
        body_size: Size,
        header: f32,
        width: f32,
        height: f32,
        ctx: &mut LayoutCtx,
    ) -> Size {
        let error = self
            .presentation_error
            .clone()
            .unwrap_or_else(|| TableDataError::invalid("invalid Table source state"));
        if error.kind == TableErrorKind::BudgetExceeded {
            self.child_bounds.fill(Rect::ZERO);
            return self.finish_layout(constraints, width, height);
        }
        let builder = presentation_error_builder(
            error,
            self.data_snapshot.revisions(),
            self.column_snapshot.revisions(),
            self.config.clone(),
        );
        let scrolling_map = self.scrolling_map;
        self.scrolling_body_mut()
            .set_cell_builder(map_builder_to_segment(builder, scrolling_map));
        if self.force_body_reset {
            match self.apply_body_content_update(GridChangeSet::reset(), ctx) {
                Ok(()) => self.force_body_reset = false,
                Err(error) => self.surface_persistent_error(error),
            }
        }
        let retained_body_size = self
            .child_bounds
            .first()
            .map(|bounds| bounds.size)
            .filter(|size| size.width > 0.0 && size.height > 0.0)
            .unwrap_or(body_size);
        if let Ok(prepared) = self
            .body()
            .prepare_viewport(retained_body_size, ctx.animation_time())
            && let Err(error) = self.body_mut().set_prepared_viewport(prepared)
        {
            self.surface_persistent_error(TableDataError::invalid(format!(
                "last valid Table geometry could not be prepared: {error}"
            )));
        }
        ctx.mark_needs_layout(self.body().element_id());
        let laid_out = ctx.layout_child(
            &mut self.children[0],
            BoxConstraints::tight(retained_body_size),
            true,
        );
        self.child_bounds.fill(Rect::ZERO);
        self.child_bounds[0] = Rect::from_xywh(0.0, header, laid_out.width, laid_out.height);
        self.finish_layout(constraints, width, height)
    }

    fn finish_layout(&mut self, constraints: BoxConstraints, width: f32, height: f32) -> Size {
        self.dirty.clear_layout();
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.diagnostics.inbox_overflow_resets = self.pending.overflow_resets();
            let (row_reads, cell_reads, descriptor_reads) = self.read_counters.snapshot();
            self.diagnostics.source_row_reads = row_reads;
            self.diagnostics.source_cell_reads = cell_reads;
            self.diagnostics.source_descriptor_reads = descriptor_reads;
            checked_increment(&mut self.diagnostics.full_layouts, "full layouts");
            let scrolling = self.scrolling_body().diagnostics_snapshot();
            let frozen = self
                .frozen_body()
                .map(VirtualGridElement::diagnostics_snapshot);
            self.diagnostics.realized_frozen_body_cells =
                frozen.as_ref().map_or(0, |grid| grid.realized_cells as u64);
            self.diagnostics.realized_body_cells =
                scrolling.realized_cells as u64 + self.diagnostics.realized_frozen_body_cells;
            self.diagnostics.body_mounts = self.retired_diagnostics.body_mounts
                + scrolling.mounts as u64
                + frozen.as_ref().map_or(0, |grid| grid.mounts as u64);
            self.diagnostics.body_unmounts = self.retired_diagnostics.body_unmounts
                + scrolling.unmounts as u64
                + frozen.as_ref().map_or(0, |grid| grid.unmounts as u64);
            self.diagnostics.body_cell_layouts = self.retired_diagnostics.body_cell_layouts
                + scrolling.cell_layouts as u64
                + frozen.as_ref().map_or(0, |grid| grid.cell_layouts as u64);
            let row_axis = self.row_axis.snapshot();
            self.diagnostics.sparse_metric_nodes = row_axis
                .sparse_node_count()
                .checked_add(self.applied_scrolling_axis.sparse_node_count())
                .and_then(|nodes| {
                    self.applied_frozen_axis
                        .as_ref()
                        .map_or(Some(nodes), |axis| {
                            nodes.checked_add(axis.sparse_node_count())
                        })
                })
                .and_then(|nodes| u64::try_from(nodes).ok())
                .expect("Table sparse metric-node count is not representable");
            let mut rows = std::mem::take(&mut self.diagnostic_rows);
            rows.clear();
            self.scrolling_body().visit_realized_cells(|cell, _| {
                rows.insert(cell.row);
            });
            if let Some(frozen) = self.frozen_body() {
                frozen.visit_realized_cells(|cell, _| {
                    rows.insert(cell.row);
                });
            }
            self.diagnostics.realized_rows = rows.len() as u64;
            self.diagnostic_rows = rows;
            self.diagnostics.retained_window_cell_capacity =
                self.scrolling_body().retained_cell_capacity() as u64
                    + self
                        .frozen_body()
                        .map_or(0, |grid| grid.retained_cell_capacity() as u64);
            let scrolling_header = self.scrolling_header().diagnostics_snapshot();
            let frozen_header = self
                .frozen_header()
                .map(HeaderElement::diagnostics_snapshot);
            self.diagnostics.realized_frozen_headers =
                frozen_header.map_or(0, |header| header.realized as u64);
            self.diagnostics.realized_header_cells =
                scrolling_header.realized as u64 + self.diagnostics.realized_frozen_headers;
            self.diagnostics.header_mounts = self.retired_diagnostics.header_mounts
                + scrolling_header.mounts
                + frozen_header.map_or(0, |header| header.mounts);
            self.diagnostics.header_unmounts = self.retired_diagnostics.header_unmounts
                + scrolling_header.unmounts
                + frozen_header.map_or(0, |header| header.unmounts);
            let (row_queries, column_queries) = self.checkpoint_axis_queries(true);
            self.diagnostics.row_axis_range_sum_lookups = row_queries;
            self.diagnostics.column_axis_range_sum_lookups = column_queries;
            self.publish_current_diagnostics();
        }
        constraints.constrain(Size::new(width, height))
    }

    fn layout_build_context<'a>(
        &self,
        environment: &'a kui::environment::Environment,
    ) -> BuildContext<'a> {
        match (
            self.state_storage.as_ref(),
            self.dirty_registry.as_ref(),
            self.redraw_signal.as_ref(),
        ) {
            (Some(storage), Some(registry), Some(redraw)) => BuildContext::with_state_support(
                environment,
                Arc::clone(registry),
                Arc::clone(storage),
                redraw.clone(),
            ),
            (None, Some(registry), _) => {
                BuildContext::with_dirty_registry(environment, Arc::clone(registry))
            }
            _ => BuildContext::new(environment),
        }
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn fold_retired_grid_diagnostics(
        &mut self,
        snapshot: kui::composites::GridDiagnosticsSnapshot,
    ) {
        let retired = &mut self.retired_diagnostics;
        retired.body_mounts = retired
            .body_mounts
            .checked_add(snapshot.mounts as u64)
            .expect("retired Table body mount counter exhausted");
        retired.body_unmounts = retired
            .body_unmounts
            .checked_add(snapshot.unmounts as u64)
            .expect("retired Table body unmount counter exhausted");
        retired.body_cell_layouts = retired
            .body_cell_layouts
            .checked_add(snapshot.cell_layouts as u64)
            .expect("retired Table body cell-layout counter exhausted");
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn fold_retired_header_diagnostics(
        &mut self,
        snapshot: crate::header::HeaderDiagnosticsSnapshot,
    ) {
        let retired = &mut self.retired_diagnostics;
        retired.header_mounts = retired
            .header_mounts
            .checked_add(snapshot.mounts)
            .expect("retired Table header mount counter exhausted");
        retired.header_unmounts = retired
            .header_unmounts
            .checked_add(snapshot.unmounts)
            .expect("retired Table header unmount counter exhausted");
    }

    fn prepare_frozen_topology(
        &self,
        axes: &ColumnSegmentAxes,
        row_axis: AxisExtents,
        data: &Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
        columns: &Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
        ctx: &mut LayoutCtx,
    ) -> Result<PreparedFrozenTopology, TableDataError> {
        let needs_frozen = axes.frozen_map.count() > TableIndex::ZERO;
        if needs_frozen == self.has_frozen_children {
            return Ok(PreparedFrozenTopology::Unchanged);
        }

        if needs_frozen {
            // Construct both peers completely before mutating the retained
            // child topology. Header construction and later viewport preflight
            // may fail while the last usable pair remains untouched.
            let mut build = self.layout_build_context(ctx.environment());
            build.set_runtime_context(ctx.runtime_context().cloned().or_else(|| {
                self.mount_ctx
                    .as_ref()
                    .map(|mount| mount.runtime_context().clone())
            }));
            let body = build_segment_body_grid(
                &self.config,
                row_axis,
                axes.frozen.clone(),
                false,
                &mut build,
            );
            let frame = HeaderFrame::new(
                Arc::clone(columns),
                data.committed_state().sort.clone(),
                data.revisions(),
            );
            let header = ElementNode::new(HeaderElement::new(
                frame,
                axes.frozen_map,
                self.config.header_height as f32,
                self.config.style,
                &build,
            )?);
            Ok(PreparedFrozenTopology::Add { body, header })
        } else {
            Ok(PreparedFrozenTopology::Remove)
        }
    }

    fn commit_frozen_topology(&mut self, topology: PreparedFrozenTopology, ctx: &mut LayoutCtx) {
        if matches!(topology, PreparedFrozenTopology::Unchanged) {
            return;
        }
        let effects = self.interaction.cancel_all();
        let _ = self.apply_header_interaction_effects(effects);

        match topology {
            PreparedFrozenTopology::Unchanged => {}
            PreparedFrozenTopology::Add {
                mut body,
                mut header,
            } => {
                if let Some(mut mount) = self.mount_ctx.clone() {
                    mount.mount_tree(body.as_element_mut());
                    mount.mount_tree(header.as_element_mut());
                }
                self.children.insert(1, body);
                self.child_bounds.insert(1, Rect::ZERO);
                self.children.push(header);
                self.child_bounds.push(Rect::ZERO);
                self.has_frozen_children = true;
            }
            PreparedFrozenTopology::Remove => {
                debug_assert!(self.children.len() >= 4);
                let mut header = self.children.remove(3);
                self.child_bounds.remove(3);
                let mut body = self.children.remove(1);
                self.child_bounds.remove(1);
                ctx.unmount_tree(header.as_element_mut());
                ctx.unmount_tree(body.as_element_mut());
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                {
                    let body_snapshot = body
                        .as_element()
                        .as_any()
                        .downcast_ref::<VirtualGridElement>()
                        .expect("retired frozen body remains a VirtualGridElement")
                        .diagnostics_snapshot();
                    let header_snapshot = header
                        .as_element()
                        .as_any()
                        .downcast_ref::<HeaderElement<CellInput, ColumnKey>>()
                        .expect("retired frozen header remains a HeaderElement")
                        .diagnostics_snapshot();
                    self.fold_retired_grid_diagnostics(body_snapshot);
                    self.fold_retired_header_diagnostics(header_snapshot);
                }
                self.has_frozen_children = false;
                self.applied_frozen_axis = None;
            }
        }
    }

    fn submit_intrinsic_column_measurements(
        &mut self,
        frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
    ) -> Result<(), TableDataError> {
        let scrolling_map = self.scrolling_map;
        let frozen_map = self.frozen_map;
        let origin = ColumnMeasurementOrigin::from_revisions(frame.column_revisions);
        let mut reports = Vec::<ColumnMeasurement<ColumnKey>>::new();
        if let Some(pending) = self.pending_column_measurements.take()
            && pending.origin() == origin
        {
            reports.extend(pending.measurements().iter().cloned());
        }
        reports.extend(body_intrinsic_measurements(
            self.scrolling_body_mut()
                .take_column_intrinsic_measurements(),
            scrolling_map,
            frame,
        ));
        if let Some(frozen) = self.frozen_body_mut() {
            reports.extend(body_intrinsic_measurements(
                frozen.take_column_intrinsic_measurements(),
                frozen_map,
                frame,
            ));
        }
        reports.extend(self.scrolling_header_mut().take_intrinsic_measurements());
        if let Some(header) = self.frozen_header_mut() {
            reports.extend(header.take_intrinsic_measurements());
        }
        reports.retain(|measurement| {
            measurement.extent.is_finite()
                && measurement.extent > 0.0
                && !frame.duplicate_columns.contains(&measurement.index)
                && frame.columns.get(&measurement.index).is_some_and(|projected| {
                    matches!(&projected.key, ProjectedValue::Ready(key) if key == &measurement.key)
                        && matches!(
                            &projected.descriptor,
                            ProjectedValue::Ready(descriptor)
                                if matches!(
                                    descriptor.width().kind(),
                                    crate::source::ColumnWidthKind::Intrinsic { .. }
                                )
                        )
                })
        });

        let mut by_key = rustc_hash::FxHashMap::<ColumnKey, (TableIndex, f64)>::default();
        for measurement in reports {
            by_key
                .entry(measurement.key)
                .and_modify(|(index, extent)| {
                    if measurement.index < *index {
                        *index = measurement.index;
                    }
                    *extent = extent.max(measurement.extent);
                })
                .or_insert((measurement.index, measurement.extent));
        }
        if by_key.is_empty() {
            return Ok(());
        }
        let mut batch: Vec<_> = by_key
            .into_iter()
            .map(|(key, (index, extent))| ColumnMeasurement { key, index, extent })
            .collect();
        batch.sort_unstable_by_key(|measurement| measurement.index);
        let batch = ColumnMeasurementBatch::new(origin, Arc::from(batch));
        match self.columns.try_submit_measurements(batch.clone()) {
            Ok(()) => {
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                {
                    checked_increment(
                        &mut self.diagnostics.column_metric_publications,
                        "column metric publications",
                    );
                    checked_increment(
                        &mut self.diagnostics.sparse_metric_updates,
                        "sparse metric updates",
                    );
                }
                Ok(())
            }
            Err(error) if error.kind == TableErrorKind::WouldBlock => {
                self.pending_column_measurements = Some(batch);
                Ok(())
            }
            Err(error) if error.kind == TableErrorKind::StaleIntent => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn body(&self) -> &VirtualGridElement {
        self.scrolling_body()
    }

    fn body_mut(&mut self) -> &mut VirtualGridElement {
        self.scrolling_body_mut()
    }

    fn row_hover_enabled(&self) -> bool {
        !self.config.style.row_hover_color().is_transparent()
    }

    fn selection_revisions(&self) -> crate::selection::SelectionRevisions {
        let data = self.data_snapshot.revisions();
        let columns = self.column_snapshot.revisions();
        crate::selection::SelectionRevisions {
            data_ordering: data.ordering,
            data_universe: data.universe,
            column_order: columns.order,
            column_schema: columns.schema,
        }
    }

    fn body_cell_at_table_point(&self, point: Point) -> Option<CellVicinity> {
        let (bounds, viewport, columns, segment) = if let Some(index) = self.frozen_body_index()
            && self.child_bounds.get(index).is_some_and(|bounds| {
                bounds.width() > 0.0 && bounds.height() > 0.0 && bounds.contains(point)
            }) {
            (
                self.child_bounds[index],
                self.frozen_body()?.viewport_state(),
                self.applied_frozen_axis.as_ref()?,
                self.frozen_map,
            )
        } else {
            let bounds = *self.child_bounds.first()?;
            if bounds.width() <= 0.0 || bounds.height() <= 0.0 || !bounds.contains(point) {
                return None;
            }
            (
                bounds,
                self.scrolling_body().viewport_state(),
                &self.applied_scrolling_axis,
                self.scrolling_map,
            )
        };

        let local_x = f64::from(point.x - bounds.left()) + f64::from(viewport.local_displacement.x);
        let local_y = f64::from(point.y - bounds.top()) + f64::from(viewport.local_displacement.y);
        let local_column = columns
            .advance(viewport.position.columns, local_x)
            .ok()?
            .leading();
        let row = self
            .row_axis
            .snapshot()
            .advance(viewport.position.rows, local_y)
            .ok()?
            .leading();
        if row >= self.data_snapshot.row_count() || local_column >= segment.count() {
            return None;
        }
        Some(CellVicinity {
            row,
            col: segment.to_global(local_column).ok()?,
        })
    }

    fn ready_action_target(
        &self,
        cell: CellVicinity,
    ) -> Option<(RowKey, ColumnKey, crate::source::ColumnCapabilities)> {
        if matches!(
            self.cell_policies.read().get(&cell),
            Some(CellPolicy::Placeholder)
        ) {
            return None;
        }
        let frame = self.frame_projection.as_ref()?;
        if frame.data_revisions != self.data_snapshot.revisions()
            || frame.column_revisions != self.column_snapshot.revisions()
            || frame.duplicate_rows.contains(&cell.row)
            || frame.duplicate_columns.contains(&cell.col)
        {
            return None;
        }
        let ProjectedValue::Ready(row_key) = frame.rows.get(&cell.row)? else {
            return None;
        };
        let column = frame.columns.get(&cell.col)?;
        let ProjectedValue::Ready(column_key) = &column.key else {
            return None;
        };
        let ProjectedValue::Ready(descriptor) = &column.descriptor else {
            return None;
        };
        (descriptor.key() == column_key).then(|| {
            (
                row_key.clone(),
                column_key.clone(),
                descriptor.capabilities(),
            )
        })
    }

    fn column_capabilities_at(
        &self,
        cell: CellVicinity,
    ) -> Option<crate::source::ColumnCapabilities> {
        let frame = self.frame_projection.as_ref()?;
        if frame.column_revisions != self.column_snapshot.revisions()
            || frame.duplicate_columns.contains(&cell.col)
        {
            return None;
        }
        let column = frame.columns.get(&cell.col)?;
        let ProjectedValue::Ready(column_key) = &column.key else {
            return None;
        };
        let ProjectedValue::Ready(descriptor) = &column.descriptor else {
            return None;
        };
        (descriptor.key() == column_key).then(|| descriptor.capabilities())
    }

    fn dispatch_cell_or_row_action(&self, cell: CellVicinity, modifiers: Modifiers) -> bool {
        let Some((row_key, column_key, capabilities)) = self.ready_action_target(cell) else {
            return false;
        };
        self.config.actions.dispatch(
            row_key,
            column_key,
            cell.row,
            cell.col,
            capabilities.row_header,
            modifiers,
        )
    }

    fn primary_modifier(modifiers: Modifiers) -> bool {
        if cfg!(target_os = "macos") {
            modifiers.super_key
        } else {
            modifiers.control
        }
    }

    fn inclusive_cell_range(anchor: CellVicinity, active: CellVicinity) -> Option<CellRange> {
        let row_start = anchor.row.min(active.row);
        let row_end = anchor.row.max(active.row).checked_add(1).ok()?;
        let column_start = anchor.col.min(active.col);
        let column_end = anchor.col.max(active.col).checked_add(1).ok()?;
        Some(CellRange::new(
            AxisRange::new(row_start, row_end).ok()?,
            AxisRange::new(column_start, column_end).ok()?,
        ))
    }

    fn selection_pointer_state(
        &self,
        cell: CellVicinity,
        modifiers: Modifiers,
    ) -> SelectionPointerState {
        let revisions = self.selection_revisions();
        let current = self
            .selection
            .as_ref()
            .map(|selection| selection.snapshot());
        let current_cells = current
            .as_ref()
            .map_or_else(crate::selection::CellSelection::default, |current| {
                current.cells.clone()
            });
        let same_revisions = current_cells.revisions == revisions;
        let row_header = self
            .column_capabilities_at(cell)
            .is_some_and(|capabilities| capabilities.row_header);
        let retained_anchor = same_revisions
            .then_some(current_cells.anchor.or(current_cells.active))
            .flatten()
            .map(|(row, col)| CellVicinity { row, col });
        let anchor = if row_header && modifiers.shift {
            self.row_header_anchor
                .filter(|anchor| anchor.revisions == revisions)
                .map_or(cell, |anchor| CellVicinity::new(anchor.row, cell.col))
        } else if modifiers.shift {
            retained_anchor.unwrap_or(cell)
        } else {
            cell
        };
        SelectionPointerState {
            revisions,
            pressed: cell,
            anchor,
            latest: cell,
            modifiers,
            row_header,
            baseline: if same_revisions {
                current_cells
            } else {
                crate::selection::CellSelection::default()
            },
        }
    }

    fn cells_for_pointer_state(
        state: &SelectionPointerState,
    ) -> Option<crate::selection::CellSelection> {
        let range = Self::inclusive_cell_range(state.anchor, state.latest)?;
        let mut next = if Self::primary_modifier(state.modifiers) {
            state.baseline.clone()
        } else {
            crate::selection::CellSelection::default()
        };
        if Self::primary_modifier(state.modifiers) {
            next.regions.toggle(range);
        } else {
            next.regions.clear();
            next.regions.add(range);
        }
        next.active = Some((state.latest.row, state.latest.col));
        next.anchor = Some((state.anchor.row, state.anchor.col));
        next.revisions = state.revisions;
        Some(next)
    }

    fn publish_pointer_selection(&mut self, state: &SelectionPointerState) -> bool {
        if state.row_header {
            return self.publish_row_header_selection(state);
        }
        self.row_header_anchor = None;
        self.active_cell = Some((state.latest.row, state.latest.col));
        *self.known_selection_active.lock() = self.active_cell;
        self.active_pin_target = Some(state.latest);
        let Some(selection) = self.selection.as_ref() else {
            return false;
        };
        let Some(next) = Self::cells_for_pointer_state(state) else {
            return false;
        };
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        let allocation_before = kui::alloc_counter::AllocSnapshot::current_thread();
        if !state.modifiers.shift && !Self::primary_modifier(state.modifiers) {
            selection
                .replace_interaction_selection(crate::selection::RowSelection::default(), next);
        } else {
            selection.replace_interaction_cells(next);
        }
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.diagnostics.selection_update_allocations = u64::try_from(
                kui::alloc_counter::AllocSnapshot::current_thread()
                    .delta_since(allocation_before)
                    .allocs,
            )
            .unwrap_or(u64::MAX);
        }
        true
    }

    fn publish_row_header_selection(&mut self, state: &SelectionPointerState) -> bool {
        self.active_cell = None;
        *self.known_selection_active.lock() = None;
        self.active_pin_target = None;
        self.clear_active_pins();
        let Some(selection) = self.selection.as_ref() else {
            return false;
        };
        let current = selection.snapshot();
        let primary = Self::primary_modifier(state.modifiers);
        let mut rows = if primary {
            current.rows.clone()
        } else {
            crate::selection::RowSelection::default()
        };
        let is_range = state.modifiers.shift || state.latest.row != state.pressed.row;
        if is_range {
            let start = state.anchor.row.min(state.latest.row);
            let Some(end) = state.anchor.row.max(state.latest.row).checked_add(1).ok() else {
                return false;
            };
            let Ok(range) = AxisRange::new(start, end) else {
                return false;
            };
            rows.add_range(state.revisions.data_ordering, range);
        } else {
            match self.data_snapshot.row_key(state.latest.row) {
                TableLoadState::Ready(key) if primary => rows.toggle_key(key),
                TableLoadState::Ready(key) => rows.select_key(key),
                TableLoadState::Loading
                | TableLoadState::Stale(_)
                | TableLoadState::Empty
                | TableLoadState::Error(_) => {
                    let Some(end) = state.latest.row.checked_add(1).ok() else {
                        return false;
                    };
                    let Ok(range) = AxisRange::new(state.latest.row, end) else {
                        return false;
                    };
                    if primary {
                        rows.toggle_range(state.revisions.data_ordering, range);
                    } else {
                        rows.add_range(state.revisions.data_ordering, range);
                    }
                }
            }
        }
        selection.replace_interaction_selection(rows, crate::selection::CellSelection::default());
        if !state.modifiers.shift {
            self.row_header_anchor = Some(RowHeaderAnchor {
                row: state.pressed.row,
                revisions: state.revisions,
            });
        }
        true
    }

    fn move_selection_session(&mut self, cursor: Point, table_bounds: Rect) -> EventInvalidation {
        if self.budget_blocked() {
            return self.end_selection_session();
        }
        let revisions = self.selection_revisions();
        let _ = self.interaction.begin_selection_drag(revisions);
        if !self.interaction.has_selection_interaction() {
            return EventInvalidation::NONE;
        }
        let local = Point::new(
            cursor.x - table_bounds.left(),
            cursor.y - table_bounds.top(),
        );
        self.update_selection_autoscroll_cursor(local);
        let Some(cell) = self.body_cell_at_table_point(local) else {
            // Leaving the body keeps the cooperative session alive. Edge
            // autoscroll consumes this same retained drag state later.
            return EventInvalidation::NONE;
        };
        let Some(state) = self.interaction.update_selection_drag(cell, revisions) else {
            return EventInvalidation::NONE;
        };
        let _ = self.publish_pointer_selection(&state);
        self.refresh_active_pins_from_current_frame();
        EventInvalidation::PAINT.union(EventInvalidation::ACCESSIBILITY)
    }

    fn end_selection_session(&mut self) -> EventInvalidation {
        let effects = self.interaction.cancel_selection();
        self.apply_header_interaction_effects(effects)
    }

    fn body_surface_bounds(&self) -> Option<Rect> {
        let scrolling = *self.child_bounds.first()?;
        if scrolling.height() <= 0.0 {
            return None;
        }
        let mut left = scrolling.left();
        let mut right = scrolling.right();
        if let Some(index) = self.frozen_body_index() {
            let frozen = self.child_bounds[index];
            if frozen.height() > 0.0 {
                left = left.min(frozen.left());
                right = right.max(frozen.right());
            }
        }
        (right > left)
            .then(|| Rect::from_xywh(left, scrolling.top(), right - left, scrolling.height()))
    }

    fn selection_edge_penetration(&self, cursor: Point) -> Option<Point> {
        const EDGE_ZONE: f32 = 32.0;
        let body = self.body_surface_bounds()?;
        let penetration = |coordinate: f32, leading: f32, trailing: f32| {
            if coordinate < leading + EDGE_ZONE {
                -(leading + EDGE_ZONE - coordinate).min(EDGE_ZONE)
            } else if coordinate > trailing - EDGE_ZONE {
                (coordinate - (trailing - EDGE_ZONE)).min(EDGE_ZONE)
            } else {
                0.0
            }
        };
        let value = Point::new(
            penetration(cursor.x, body.left(), body.right()),
            penetration(cursor.y, body.top(), body.bottom()),
        );
        (value.x != 0.0 || value.y != 0.0).then_some(value)
    }

    fn update_selection_autoscroll_cursor(&mut self, cursor: Point) {
        if !self.interaction.has_selection_interaction()
            || self.selection_edge_penetration(cursor).is_none()
        {
            self.stop_selection_autoscroll();
            return;
        }
        let last_frame = self.selection_autoscroll.and_then(|state| state.last_frame);
        self.selection_autoscroll = Some(SelectionAutoscrollState { cursor, last_frame });
        if let Some(registration) = self.selection_autoscroll_ticker.as_ref() {
            registration.resume();
        }
    }

    fn stop_selection_autoscroll(&mut self) {
        self.selection_autoscroll = None;
        if let Some(registration) = self.selection_autoscroll_ticker.as_ref() {
            registration.pause();
        }
    }

    fn advance_selection_autoscroll(&mut self, now: Instant) {
        const EDGE_ZONE: f32 = 32.0;
        const NOMINAL_FRAME: Duration = Duration::from_nanos(16_666_667);
        const MAX_FRAME: Duration = Duration::from_millis(50);

        let Some(mut state) = self.selection_autoscroll else {
            return;
        };
        if !self.interaction.has_selection_interaction() {
            self.stop_selection_autoscroll();
            return;
        }
        let Some(penetration) = self.selection_edge_penetration(state.cursor) else {
            self.stop_selection_autoscroll();
            return;
        };
        let elapsed = match state.last_frame {
            None => NOMINAL_FRAME,
            Some(previous) => now.checked_duration_since(previous).unwrap_or_default(),
        }
        .min(MAX_FRAME);
        state.last_frame = Some(now);
        self.selection_autoscroll = Some(state);
        if elapsed.is_zero() {
            return;
        }

        let viewport_bounds = self.child_bounds[0];
        if viewport_bounds.width() <= 0.0 || viewport_bounds.height() <= 0.0 {
            self.stop_selection_autoscroll();
            return;
        }
        // Four viewport lengths per second is exactly one viewport per
        // 250 ms. Penetration scales linearly through the 32 px edge zone.
        let delta_x =
            viewport_bounds.width() * 4.0 * (penetration.x / EDGE_ZONE) * elapsed.as_secs_f32();
        let delta_y =
            viewport_bounds.height() * 4.0 * (penetration.y / EDGE_ZONE) * elapsed.as_secs_f32();
        let viewport = Rect::from_xywh(0.0, 0.0, viewport_bounds.width(), viewport_bounds.height());
        let target = Rect::from_xywh(
            if delta_x < 0.0 {
                delta_x
            } else if delta_x > 0.0 {
                viewport.width() + delta_x
            } else {
                viewport.width() / 2.0
            },
            if delta_y < 0.0 {
                delta_y
            } else if delta_y > 0.0 {
                viewport.height() + delta_y
            } else {
                viewport.height() / 2.0
            },
            0.0,
            0.0,
        );
        let before = self.scrolling_body().viewport_state();
        let _ = self
            .scrolling_body_mut()
            .scroll_rect_into_view(target, viewport, now);
        let authoritative = self.scrolling_body().viewport_state();
        if authoritative == before {
            self.stop_selection_autoscroll();
            return;
        }
        if let Some(frozen) = self.frozen_body_mut() {
            let _ = frozen.set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: authoritative.position.rows,
                    columns: AxisPosition::START,
                },
                local_displacement: Point::new(0.0, authoritative.local_displacement.y),
            });
        }

        if let Some(body) = self.body_surface_bounds() {
            let cursor = Point::new(
                state.cursor.x.clamp(body.left() + 0.5, body.right() - 0.5),
                state.cursor.y.clamp(body.top() + 0.5, body.bottom() - 0.5),
            );
            if let Some(cell) = self.body_cell_at_table_point(cursor)
                && let Some(selection) = self
                    .interaction
                    .update_selection_drag(cell, self.selection_revisions())
            {
                let _ = self.publish_pointer_selection(&selection);
            }
        }
        self.dirty.mark_layout();
    }

    fn current_active_cell(&self) -> Option<CellVicinity> {
        if let Some(selection) = self.selection.as_ref() {
            let snapshot = selection.snapshot();
            if snapshot.cells.revisions == self.selection_revisions()
                && let Some((row, col)) = snapshot.cells.active
            {
                return Some(CellVicinity { row, col });
            }
            return None;
        }
        self.active_cell.map(|(row, col)| CellVicinity { row, col })
    }

    fn publish_keyboard_selection(&mut self, target: CellVicinity, extend: bool) {
        self.row_header_anchor = None;
        self.active_cell = Some((target.row, target.col));
        *self.known_selection_active.lock() = self.active_cell;
        self.active_pin_target = Some(target);
        let Some(selection) = self.selection.as_ref() else {
            return;
        };
        let revisions = self.selection_revisions();
        let current = selection.snapshot();
        let retained_anchor = (current.cells.revisions == revisions)
            .then_some(current.cells.anchor.or(current.cells.active))
            .flatten()
            .map(|(row, col)| CellVicinity { row, col });
        let anchor = if extend {
            retained_anchor.unwrap_or(target)
        } else {
            target
        };
        let Some(range) = Self::inclusive_cell_range(anchor, target) else {
            return;
        };
        let mut cells = crate::selection::CellSelection::default();
        cells.regions.add(range);
        cells.active = Some((target.row, target.col));
        cells.anchor = Some((anchor.row, anchor.col));
        cells.revisions = revisions;
        if extend {
            selection.replace_interaction_cells(cells);
        } else {
            selection
                .replace_interaction_selection(crate::selection::RowSelection::default(), cells);
        }
    }

    fn clear_active_pins(&mut self) {
        if let Some(pin) = self.active_body_pin.take() {
            match pin.segment {
                HeaderSegment::Scrolling => self.scrolling_body_mut().unpin_identity(&pin.identity),
                HeaderSegment::Frozen => {
                    if let Some(body) = self.frozen_body_mut() {
                        body.unpin_identity(&pin.identity);
                    }
                }
            }
        }
        if let Some(pin) = self.active_header_pin.take()
            && let Some(header) = self.header_mut_for_segment(pin.segment)
        {
            header.unpin_key(&pin.key, HeaderPinOwner::ActiveCell);
        }
    }

    fn refresh_active_pins(
        &mut self,
        frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
    ) -> Result<(), AxisGeometryError> {
        let Some(target) = self.active_pin_target else {
            self.clear_active_pins();
            return Ok(());
        };
        if self
            .active_body_pin
            .as_ref()
            .is_some_and(|pin| pin.cell != target)
        {
            self.clear_active_pins();
        }
        if !frame.rows.contains_key(&target.row) || !frame.columns.contains_key(&target.col) {
            // The existing identity remains pinned while its active logical
            // coordinate is outside the current projection. No source scan or
            // off-window realization is permitted merely to refresh it.
            return Ok(());
        }
        let (segment, local) = if let Some(local) = self.frozen_map.to_local(target.col) {
            (HeaderSegment::Frozen, local)
        } else if let Some(local) = self.scrolling_map.to_local(target.col) {
            (HeaderSegment::Scrolling, local)
        } else {
            return Err(AxisGeometryError::IndexOutOfBounds);
        };
        if self.active_body_pin.as_ref().is_some_and(|pin| {
            pin.cell == target
                && pin.segment == segment
                && pin.data_revisions == frame.data_revisions
                && pin.column_revisions == frame.column_revisions
        }) {
            return Ok(());
        }

        let refresh_identity = self.active_body_pin.as_ref().is_some_and(|pin| {
            pin.cell == target
                && pin.segment == segment
                && (pin.data_revisions != frame.data_revisions
                    || pin.column_revisions != frame.column_revisions)
        });
        self.clear_active_pins();
        let local_target = CellVicinity::new(target.row, local);
        let identity = if segment == HeaderSegment::Frozen {
            let body = self
                .frozen_body_mut()
                .ok_or(AxisGeometryError::IndexOutOfBounds)?;
            if refresh_identity {
                body.refresh_cell_pin_identity(local_target)?
            } else {
                body.pin_cell(local_target)?
            }
        } else {
            let body = self.scrolling_body_mut();
            if refresh_identity {
                body.refresh_cell_pin_identity(local_target)?
            } else {
                body.pin_cell(local_target)?
            }
        };
        self.active_body_pin = Some(ActiveBodyPin {
            cell: target,
            segment,
            identity,
            data_revisions: frame.data_revisions,
            column_revisions: frame.column_revisions,
        });

        let Some(column) = frame.columns.get(&target.col) else {
            return Ok(());
        };
        let (ProjectedValue::Ready(key), ProjectedValue::Ready(descriptor)) =
            (&column.key, &column.descriptor)
        else {
            return Ok(());
        };
        if descriptor.key() != key || frame.duplicate_columns.contains(&target.col) {
            return Ok(());
        }
        if let Some(header) = self.header_mut_for_segment(segment) {
            header.pin_key(key.clone(), HeaderPinOwner::ActiveCell);
            self.active_header_pin = Some(HeaderPin {
                key: key.clone(),
                segment,
            });
        }
        Ok(())
    }

    fn refresh_active_pins_from_current_frame(&mut self) {
        let Some(frame) = self.frame_projection.clone() else {
            return;
        };
        if let Err(error) = self.refresh_active_pins(&frame) {
            self.surface_persistent_error(table_axis_error("active Table pin failed", error));
        }
    }

    fn keyboard_page_row(&self, row: TableIndex, forward: bool) -> TableIndex {
        let rows = self.row_axis.snapshot();
        let Some(last) = rows.count().checked_sub(1).ok() else {
            return TableIndex::ZERO;
        };
        let viewport = self
            .child_bounds
            .first()
            .map_or(0.0, |bounds| bounds.height())
            .max(1.0);
        let origin = AxisPosition::new(row.min(last), 0.0).unwrap_or(AxisPosition::START);
        let delta = f64::from(viewport).copysign(if forward { 1.0 } else { -1.0 });
        let candidate = rows
            .advance(origin, delta)
            .map_or(row, AxisPosition::leading)
            .min(last);
        if forward && candidate <= row {
            row.checked_add(1).unwrap_or(last).min(last)
        } else if !forward && candidate >= row {
            row.checked_sub(1).unwrap_or(TableIndex::ZERO)
        } else {
            candidate
        }
    }

    fn reveal_table_cell(
        &mut self,
        target: CellVicinity,
        alignment: RevealAlignment,
    ) -> Result<bool, AxisGeometryError> {
        let before = self.scrolling_body().viewport_state();
        if let Some(local_column) = self.scrolling_map.to_local(target.col) {
            self.scrolling_body_mut()
                .reveal_cell(CellVicinity::new(target.row, local_column), alignment)?;
        } else if let Some(local_column) = self.frozen_map.to_local(target.col) {
            let desired_rows = self
                .frozen_body_mut()
                .ok_or(AxisGeometryError::IndexOutOfBounds)?
                .reveal_cell(CellVicinity::new(target.row, local_column), alignment)?
                .rows;
            let current_columns = self.scrolling_body().position().columns;
            self.scrolling_body_mut().set_position(GridPosition {
                rows: desired_rows,
                columns: current_columns,
            })?;
        } else {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }

        let authoritative = self.scrolling_body().viewport_state();
        if let Some(frozen) = self.frozen_body_mut() {
            frozen.set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: authoritative.position.rows,
                    columns: AxisPosition::START,
                },
                local_displacement: Point::new(0.0, authoritative.local_displacement.y),
            })?;
        }
        Ok(self.scrolling_body().viewport_state() != before)
    }

    fn set_active_target(&mut self, row: TableIndex, column: TableIndex) {
        let active = Some((row, column));
        if let Some(selection) = &self.selection {
            let data = self.data_snapshot.revisions();
            let columns = self.column_snapshot.revisions();
            selection.set_active(
                crate::selection::SelectionRevisions {
                    data_ordering: data.ordering,
                    data_universe: data.universe,
                    column_order: columns.order,
                    column_schema: columns.schema,
                },
                row,
                column,
            );
        } else if let Some(registry) = self
            .mount_ctx
            .as_ref()
            .and_then(MountContext::dirty_registry)
        {
            registry.mark_dirty_with_kind(self.owner_id, kui::component::DirtyKind::Paint);
            registry.record_accessibility_changed(self.owner_id);
        }
        self.active_cell = active;
        *self.known_selection_active.lock() = active;
        self.active_pin_target = Some(CellVicinity::new(row, column));
        self.refresh_active_pins_from_current_frame();
    }

    fn active_accessibility_element_id(&self) -> Option<ElementId> {
        let (row, global_column) = self
            .current_active_cell()
            .map(|cell| (cell.row, cell.col))?;
        if let Some(local) = self.scrolling_map.to_local(global_column) {
            return self
                .scrolling_body()
                .realized_cell_element_id(CellVicinity::new(row, local));
        }
        let local = self.frozen_map.to_local(global_column)?;
        self.frozen_body()?
            .realized_cell_element_id(CellVicinity::new(row, local))
    }

    fn accessibility_scroll_fractions(&self) -> (f64, f64) {
        let position = self.scrolling_body().position();
        let viewport = self
            .child_bounds
            .first()
            .map_or(Size::ZERO, |bounds| bounds.size);
        let rows = self
            .row_axis
            .snapshot()
            .scroll_fraction(position.rows, f64::from(viewport.height))
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let columns = self
            .applied_scrolling_axis
            .scroll_fraction(position.columns, f64::from(viewport.width))
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        (rows, columns)
    }

    fn set_accessibility_scroll_fractions(
        &mut self,
        x: f64,
        y: f64,
    ) -> Result<bool, AxisGeometryError> {
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
        {
            return Err(AxisGeometryError::NonFiniteOffset);
        }
        let viewport = self
            .child_bounds
            .first()
            .map_or(Size::ZERO, |bounds| bounds.size);
        let rows = self
            .row_axis
            .snapshot()
            .position_at_scroll_fraction(y, f64::from(viewport.height))?;
        let columns = self
            .applied_scrolling_axis
            .position_at_scroll_fraction(x, f64::from(viewport.width))?;
        let before = self.scrolling_body().position();
        self.scrolling_body_mut()
            .set_position(GridPosition { rows, columns })?;
        self.synchronize_frozen_rows()?;
        Ok(self.scrolling_body().position() != before)
    }

    fn scroll_accessibility_page(
        &mut self,
        horizontal_pages: f64,
        vertical_pages: f64,
    ) -> Result<bool, AxisGeometryError> {
        let viewport = self
            .child_bounds
            .first()
            .map_or(Size::ZERO, |bounds| bounds.size);
        let before = self.scrolling_body().position();
        let rows = self.row_axis.snapshot().advance(
            before.rows,
            vertical_pages * f64::from(viewport.height.max(1.0)),
        )?;
        let columns = self.applied_scrolling_axis.advance(
            before.columns,
            horizontal_pages * f64::from(viewport.width.max(1.0)),
        )?;
        self.scrolling_body_mut()
            .set_position(GridPosition { rows, columns })?;
        self.synchronize_frozen_rows()?;
        Ok(self.scrolling_body().position() != before)
    }

    fn synchronize_frozen_rows(&mut self) -> Result<(), AxisGeometryError> {
        let authoritative = self.scrolling_body().viewport_state();
        if let Some(frozen) = self.frozen_body_mut() {
            frozen.set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: authoritative.position.rows,
                    columns: AxisPosition::START,
                },
                local_displacement: Point::new(0.0, authoritative.local_displacement.y),
            })?;
        }
        Ok(())
    }

    fn handle_keyboard_event(&mut self, event: &KeyboardEvent) -> EventOutcome {
        let KeyboardEvent::Pressed { key, modifiers, .. } = event else {
            return EventOutcome::ignored();
        };
        if matches!(key, Key::Named(NamedKey::Enter)) {
            return self
                .current_active_cell()
                .filter(|cell| self.dispatch_cell_or_row_action(*cell, *modifiers))
                .map_or_else(EventOutcome::ignored, |_| EventOutcome::handled());
        }
        if matches!(key, Key::Character('a' | 'A'))
            && Self::primary_modifier(*modifiers)
            && let Some(selection) = self.selection.as_ref()
        {
            self.row_header_anchor = None;
            let active = self.current_active_cell().map(|cell| (cell.row, cell.col));
            selection.select_all_rows_and_cells(
                self.selection_revisions(),
                self.data_snapshot.row_count(),
                self.column_snapshot.column_count(),
                active,
            );
            return EventOutcome::handled().with_invalidation(
                EventInvalidation::PAINT.union(EventInvalidation::ACCESSIBILITY),
            );
        }

        let row_count = self.data_snapshot.row_count();
        let column_count = self.column_snapshot.column_count();
        let (Some(last_row), Some(last_column)) = (
            row_count.checked_sub(1).ok(),
            column_count.checked_sub(1).ok(),
        ) else {
            return EventOutcome::ignored();
        };
        let active = self
            .current_active_cell()
            .unwrap_or(CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO));
        let active = CellVicinity::new(active.row.min(last_row), active.col.min(last_column));
        let Key::Named(named) = key else {
            return EventOutcome::ignored();
        };
        let primary = Self::primary_modifier(*modifiers);
        let target = match named {
            NamedKey::ArrowUp => CellVicinity::new(
                active.row.checked_sub(1).unwrap_or(TableIndex::ZERO),
                active.col,
            ),
            NamedKey::ArrowDown => CellVicinity::new(
                active.row.checked_add(1).unwrap_or(last_row).min(last_row),
                active.col,
            ),
            NamedKey::ArrowLeft => CellVicinity::new(
                active.row,
                active.col.checked_sub(1).unwrap_or(TableIndex::ZERO),
            ),
            NamedKey::ArrowRight => CellVicinity::new(
                active.row,
                active
                    .col
                    .checked_add(1)
                    .unwrap_or(last_column)
                    .min(last_column),
            ),
            NamedKey::PageUp => {
                CellVicinity::new(self.keyboard_page_row(active.row, false), active.col)
            }
            NamedKey::PageDown => {
                CellVicinity::new(self.keyboard_page_row(active.row, true), active.col)
            }
            NamedKey::Home if primary => CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO),
            NamedKey::End if primary => CellVicinity::new(last_row, last_column),
            NamedKey::Home => CellVicinity::new(active.row, TableIndex::ZERO),
            NamedKey::End => CellVicinity::new(active.row, last_column),
            NamedKey::Space => active,
            _ => return EventOutcome::ignored(),
        };

        self.publish_keyboard_selection(target, modifiers.shift);
        let moved_viewport = self
            .reveal_table_cell(target, RevealAlignment::Nearest)
            .unwrap_or(false);
        self.refresh_active_pins_from_current_frame();
        let mut invalidation = EventInvalidation::PAINT.union(EventInvalidation::ACCESSIBILITY);
        if moved_viewport {
            invalidation = invalidation.union(EventInvalidation::LAYOUT);
        }
        EventOutcome::handled().with_invalidation(invalidation)
    }

    fn visible_axis_range(
        axis: &kui::composites::AxisExtentSnapshot,
        position: AxisPosition,
        displacement: f32,
        viewport_extent: f32,
    ) -> Option<AxisRange> {
        let count = axis.count();
        if count == TableIndex::ZERO || viewport_extent <= 0.0 {
            return None;
        }
        let leading = axis.advance(position, f64::from(displacement)).ok()?;
        let trailing = axis
            .advance(
                position,
                f64::from(displacement) + f64::from(viewport_extent),
            )
            .ok()?;
        let start = leading.leading().min(count);
        let mut end = trailing.leading().min(count);
        if end < count && trailing.intra_cell() > 0.0 {
            end = end.checked_add(1).ok()?.min(count);
        }
        (start < end)
            .then(|| AxisRange::new(start, end).ok())
            .flatten()
    }

    fn append_selection_bands_for_segment(
        &self,
        selected: &[CellRange],
        segment: SelectionPaintSegment<'_>,
        bands: &mut SmallVec<[SelectionPaintBand; 8]>,
    ) {
        let SelectionPaintSegment {
            kind,
            map,
            columns,
            grid,
            bounds,
        } = segment;
        if map.count() == TableIndex::ZERO || bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return;
        }
        let viewport = grid.viewport_state();
        let rows = self.row_axis.snapshot();
        let Some(visible_rows) = Self::visible_axis_range(
            &rows,
            viewport.position.rows,
            viewport.local_displacement.y,
            bounds.height(),
        ) else {
            return;
        };
        let Some(visible_local_columns) = Self::visible_axis_range(
            columns,
            viewport.position.columns,
            viewport.local_displacement.x,
            bounds.width(),
        ) else {
            return;
        };
        let Ok(visible_columns) = map.range_to_global(visible_local_columns) else {
            return;
        };
        let visible = CellRange::new(visible_rows, visible_columns);
        bands.extend(selected.iter().filter_map(|region| {
            let clipped = region.intersection(visible)?;
            Some(SelectionPaintBand {
                segment: kind,
                rows: clipped.rows,
                columns: clipped.columns,
            })
        }));
    }

    fn selection_paint_bands(&self) -> (usize, SmallVec<[SelectionPaintBand; 8]>) {
        let Some(selection) = self.selection.as_ref() else {
            return (0, SmallVec::new());
        };
        let snapshot = selection.snapshot();
        if snapshot.cells.revisions != self.selection_revisions() {
            return (0, SmallVec::new());
        }
        let selected = snapshot.cells.regions();
        let mut bands = SmallVec::with_capacity(selected.len().saturating_mul(2));
        self.append_selection_bands_for_segment(
            selected,
            SelectionPaintSegment {
                kind: HeaderSegment::Scrolling,
                map: self.scrolling_map,
                columns: &self.applied_scrolling_axis,
                grid: self.scrolling_body(),
                bounds: self.child_bounds[0],
            },
            &mut bands,
        );
        if let (Some(index), Some(columns), Some(grid)) = (
            self.frozen_body_index(),
            self.applied_frozen_axis.as_ref(),
            self.frozen_body(),
        ) {
            self.append_selection_bands_for_segment(
                selected,
                SelectionPaintSegment {
                    kind: HeaderSegment::Frozen,
                    map: self.frozen_map,
                    columns,
                    grid,
                    bounds: self.child_bounds[index],
                },
                &mut bands,
            );
        }
        bands.sort_unstable_by_key(|band| {
            (
                match band.segment {
                    HeaderSegment::Frozen => 0_u8,
                    HeaderSegment::Scrolling => 1_u8,
                },
                band.columns.start(),
                band.columns.end_exclusive(),
                band.rows.start(),
                band.rows.end_exclusive(),
            )
        });
        let mut write = 0_usize;
        for read in 0..bands.len() {
            let band = bands[read];
            if write > 0 {
                let previous = &mut bands[write - 1];
                let row_spans_touch = band.rows.start() <= previous.rows.end_exclusive();
                if previous.segment == band.segment
                    && previous.columns == band.columns
                    && row_spans_touch
                {
                    previous.rows = AxisRange::new(
                        previous.rows.start(),
                        previous.rows.end_exclusive().max(band.rows.end_exclusive()),
                    )
                    .expect("selection paint bands remain ordered");
                    continue;
                }
            }
            bands[write] = band;
            write += 1;
        }
        bands.truncate(write);
        (selected.len(), bands)
    }

    fn selection_band_rect(&self, band: SelectionPaintBand) -> Option<Rect> {
        let (map, columns, grid, bounds) = match band.segment {
            HeaderSegment::Scrolling => (
                self.scrolling_map,
                &self.applied_scrolling_axis,
                self.scrolling_body(),
                self.child_bounds[0],
            ),
            HeaderSegment::Frozen => {
                let index = self.frozen_body_index()?;
                (
                    self.frozen_map,
                    self.applied_frozen_axis.as_ref()?,
                    self.frozen_body()?,
                    self.child_bounds[index],
                )
            }
        };
        let local_start = TableIndex::new(
            band.columns
                .start()
                .get()
                .checked_sub(map.global().start().get())?,
        );
        let local_end = TableIndex::new(
            band.columns
                .end_exclusive()
                .get()
                .checked_sub(map.global().start().get())?,
        );
        let viewport = grid.viewport_state();
        let rows = self.row_axis.snapshot();
        let x0 = columns
            .relative_offset(viewport.position.columns, local_start)
            .ok()?
            - f64::from(viewport.local_displacement.x);
        let x1 = columns
            .relative_offset(viewport.position.columns, local_end)
            .ok()?
            - f64::from(viewport.local_displacement.x);
        let y0 = rows
            .relative_offset(viewport.position.rows, band.rows.start())
            .ok()?
            - f64::from(viewport.local_displacement.y);
        let y1 = rows
            .relative_offset(viewport.position.rows, band.rows.end_exclusive())
            .ok()?
            - f64::from(viewport.local_displacement.y);
        let rect = Rect::from_xywh(
            bounds.left() + checked_local_f32(x0)?,
            bounds.top() + checked_local_f32(y0)?,
            checked_local_f32(x1 - x0)?,
            checked_local_f32(y1 - y0)?,
        );
        rect.intersection(&bounds)
    }

    fn row_at_table_point(&self, point: Point) -> Option<TableIndex> {
        if !self.row_hover_enabled() {
            return None;
        }
        let body = self.child_bounds.first().copied()?;
        if body.height() <= 0.0
            || point.y < body.top()
            || point.y >= body.bottom()
            || point.x < 0.0
            || point.x
                >= self
                    .child_bounds
                    .iter()
                    .map(Rect::right)
                    .fold(0.0_f32, f32::max)
        {
            return None;
        }
        let viewport = self.scrolling_body().viewport_state();
        let local_y = point.y - body.top();
        let content_delta = f64::from(local_y) + f64::from(viewport.local_displacement.y);
        let rows = self.row_axis.snapshot();
        let position = rows.advance(viewport.position.rows, content_delta).ok()?;
        (position.leading() < rows.count()).then_some(position.leading())
    }

    /// The returned invalidation is the repaint: the host marks this
    /// element and its ancestors from the event outcome, so no flag is set
    /// here.
    fn update_hovered_row(&mut self, row: Option<TableIndex>) -> EventInvalidation {
        if self.hovered_row == row {
            return EventInvalidation::NONE;
        }
        self.hovered_row = row;
        EventInvalidation::PAINT
    }

    fn hovered_row_rect(&self, table_width: f32) -> Option<Rect> {
        let row = self.hovered_row?;
        if !self.row_hover_enabled() {
            return None;
        }
        let body = *self.child_bounds.first()?;
        let viewport = self.scrolling_body().viewport_state();
        let rows = self.row_axis.snapshot();
        let y = rows.relative_offset(viewport.position.rows, row).ok()?
            - f64::from(viewport.local_displacement.y);
        let y = checked_local_f32(y)?;
        let height = checked_local_f32(rows.extent_at(row).ok()?)?;
        Some(Rect::from_xywh(0.0, body.top() + y, table_width, height))
    }

    fn scrolling_body(&self) -> &VirtualGridElement {
        self.children[0]
            .as_element()
            .as_any()
            .downcast_ref::<VirtualGridElement>()
            .expect("Table scrolling body child must remain a VirtualGridElement")
    }

    fn scrolling_body_mut(&mut self) -> &mut VirtualGridElement {
        self.children[0]
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<VirtualGridElement>()
            .expect("Table scrolling body child must remain a VirtualGridElement")
    }

    fn body_pair_mut(&mut self) -> (&mut VirtualGridElement, Option<&mut VirtualGridElement>) {
        if self.has_frozen_children {
            let (scrolling, remainder) = self.children.split_at_mut(1);
            let scrolling = scrolling[0]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<VirtualGridElement>()
                .expect("Table scrolling body child must remain a VirtualGridElement");
            let frozen = remainder[0]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<VirtualGridElement>()
                .expect("Table frozen body child must remain a VirtualGridElement");
            (scrolling, Some(frozen))
        } else {
            (self.scrolling_body_mut(), None)
        }
    }

    fn frozen_body_index(&self) -> Option<usize> {
        self.has_frozen_children.then_some(1)
    }

    fn scrolling_header_index(&self) -> usize {
        if self.has_frozen_children { 2 } else { 1 }
    }

    fn frozen_header_index(&self) -> Option<usize> {
        self.has_frozen_children.then_some(3)
    }

    fn frozen_body(&self) -> Option<&VirtualGridElement> {
        let index = self.frozen_body_index()?;
        Some(
            self.children[index]
                .as_element()
                .as_any()
                .downcast_ref::<VirtualGridElement>()
                .expect("Table frozen body child must remain a VirtualGridElement"),
        )
    }

    fn frozen_body_mut(&mut self) -> Option<&mut VirtualGridElement> {
        let index = self.frozen_body_index()?;
        Some(
            self.children[index]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<VirtualGridElement>()
                .expect("Table frozen body child must remain a VirtualGridElement"),
        )
    }

    fn scrolling_header(&self) -> &HeaderElement<CellInput, ColumnKey> {
        let index = self.scrolling_header_index();
        self.children[index]
            .as_element()
            .as_any()
            .downcast_ref::<HeaderElement<CellInput, ColumnKey>>()
            .expect("Table scrolling header child must remain a HeaderElement")
    }

    fn scrolling_header_mut(&mut self) -> &mut HeaderElement<CellInput, ColumnKey> {
        let index = self.scrolling_header_index();
        self.children[index]
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<HeaderElement<CellInput, ColumnKey>>()
            .expect("Table scrolling header child must remain a HeaderElement")
    }

    fn frozen_header(&self) -> Option<&HeaderElement<CellInput, ColumnKey>> {
        let index = self.frozen_header_index()?;
        Some(
            self.children[index]
                .as_element()
                .as_any()
                .downcast_ref::<HeaderElement<CellInput, ColumnKey>>()
                .expect("Table frozen header child must remain a HeaderElement"),
        )
    }

    fn frozen_header_mut(&mut self) -> Option<&mut HeaderElement<CellInput, ColumnKey>> {
        let index = self.frozen_header_index()?;
        Some(
            self.children[index]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<HeaderElement<CellInput, ColumnKey>>()
                .expect("Table frozen header child must remain a HeaderElement"),
        )
    }

    fn header_mut_for_segment(
        &mut self,
        segment: HeaderSegment,
    ) -> Option<&mut HeaderElement<CellInput, ColumnKey>> {
        match segment {
            HeaderSegment::Frozen => self.frozen_header_mut(),
            HeaderSegment::Scrolling => Some(self.scrolling_header_mut()),
        }
    }

    fn header_hit_at(&self, table_point: Point) -> Option<ResolvedHeaderHit<ColumnKey>> {
        let resolve = |header: &HeaderElement<CellInput, ColumnKey>,
                       bounds: Rect,
                       segment: HeaderSegment| {
            if bounds.width() <= 0.0 || bounds.height() <= 0.0 || !bounds.contains(table_point) {
                return None;
            }
            let local = Point::new(table_point.x - bounds.left(), table_point.y - bounds.top());
            let candidate = header.hit_candidate_at(local)?;
            Some(ResolvedHeaderHit {
                target: HeaderOperationTarget {
                    key: candidate.key,
                    global_column: candidate.global_column,
                    segment,
                    capabilities: candidate.capabilities,
                    bounds: candidate.bounds,
                },
                local_x: local.x,
                on_resize_grip: candidate.grip.is_some(),
            })
        };
        if let Some(index) = self.frozen_header_index()
            && let Some(hit) = resolve(
                self.frozen_header().expect("frozen header exists"),
                self.child_bounds[index],
                HeaderSegment::Frozen,
            )
        {
            return Some(hit);
        }
        let index = self.scrolling_header_index();
        resolve(
            self.scrolling_header(),
            self.child_bounds[index],
            HeaderSegment::Scrolling,
        )
    }

    fn apply_header_interaction_effects(
        &mut self,
        effects: HeaderInteractionEffects<ColumnKey>,
    ) -> EventInvalidation {
        let HeaderInteractionEffects {
            pin,
            unpin,
            drop_indicator,
            acquire_capture,
            release_capture,
            geometry_changed,
            error,
        } = effects;
        let mut invalidation = EventInvalidation::NONE;
        if acquire_capture || release_capture {
            invalidation = invalidation.union(EventInvalidation::PAINT);
        }
        if let Some(pin) = unpin
            && let Some(header) = self.header_mut_for_segment(pin.segment)
        {
            header.unpin_key(&pin.key, HeaderPinOwner::Interaction);
            debug_assert!(!header.is_pinned_by(&pin.key, HeaderPinOwner::Interaction));
            invalidation = invalidation
                .union(EventInvalidation::LAYOUT)
                .union(EventInvalidation::PAINT);
        }
        if let Some(pin) = pin
            && let Some(header) = self.header_mut_for_segment(pin.segment)
        {
            header.pin_key(pin.key.clone(), HeaderPinOwner::Interaction);
            debug_assert!(header.is_pinned(&pin.key));
            invalidation = invalidation
                .union(EventInvalidation::LAYOUT)
                .union(EventInvalidation::PAINT);
        }
        if let Some(indicator) = drop_indicator {
            let (segment, x) = match indicator {
                HeaderDropIndicator::Set { segment, x } => (segment, Some(x)),
                HeaderDropIndicator::Clear { segment } => (segment, None),
            };
            if let Some(header) = self.header_mut_for_segment(segment) {
                header.set_drop_indicator(x);
                invalidation = invalidation.union(EventInvalidation::PAINT);
            }
        }
        if geometry_changed {
            self.column_axes_cache.clear();
            invalidation = invalidation
                .union(EventInvalidation::LAYOUT)
                .union(EventInvalidation::PAINT);
        }
        if let Some(error) = error
            && error.kind == TableErrorKind::InvalidSource
        {
            self.surface_persistent_error(error);
            invalidation = invalidation
                .union(EventInvalidation::LAYOUT)
                .union(EventInvalidation::PAINT);
        }
        if self.interaction.is_idle() {
            self.stop_reorder_autoscroll();
        }
        if !self.interaction.has_selection_interaction() {
            self.stop_selection_autoscroll();
        }
        // A paint-only change rides on the returned invalidation, which the
        // host turns into the repaint and the ancestor marks. A paint mark
        // on this element's own flags would add nothing that does: it
        // schedules no frame and no repaint boundary above reads it.
        if invalidation.needs_layout() {
            self.dirty.mark_layout();
        }
        invalidation
    }

    fn apply_header_interaction_result(
        &mut self,
        result: Result<HeaderInteractionEffects<ColumnKey>, TableDataError>,
    ) -> EventInvalidation {
        match result {
            Ok(effects) => self.apply_header_interaction_effects(effects),
            Err(error) => {
                let mut effects = self.interaction.cancel_all();
                effects.error = Some(error);
                self.apply_header_interaction_effects(effects)
            }
        }
    }

    fn begin_header_session(
        &mut self,
        cursor: Point,
        table_bounds: Rect,
    ) -> Option<(PointerSession, EventInvalidation)> {
        let table_point = Point::new(
            cursor.x - table_bounds.left(),
            cursor.y - table_bounds.top(),
        );
        let hit = self.header_hit_at(table_point)?;
        let snapshot = Arc::clone(&self.column_snapshot);
        let operation = if hit.on_resize_grip && hit.target.capabilities.resize_bounds.is_some() {
            let layout = self.committed_column_layout.clone()?;
            let result =
                self.interaction
                    .begin_resize(hit.target, cursor.x, snapshot.as_ref(), layout);
            let invalidation = self.apply_header_interaction_result(result);
            if self.interaction.is_idle() {
                return None;
            }
            (HeaderSessionOperation::Resize, invalidation)
        } else if hit.target.capabilities.reorderable {
            let result = self
                .interaction
                .begin_reorder(hit.target, hit.local_x, snapshot.as_ref());
            let invalidation = self.apply_header_interaction_result(result);
            if self.interaction.is_idle() {
                return None;
            }
            (HeaderSessionOperation::Reorder, invalidation)
        } else {
            return None;
        };
        let session = PointerSession::exclusive(
            kui::gesture::PointerId::mouse_button(MouseButton::Left),
            self.owner_id,
            cursor,
            Box::new(HeaderPointerSession::<CellInput, RowKey, ColumnKey>::new(
                operation.0,
                cursor,
            )),
        )
        .with_cursor_lock(match operation.0 {
            HeaderSessionOperation::Resize => kui::input::CursorStyle::ResizeColumn,
            HeaderSessionOperation::Reorder => kui::input::CursorStyle::Move,
        });
        Some((session, operation.1))
    }

    fn move_header_session(
        &mut self,
        operation: HeaderSessionOperation,
        cursor: Point,
        table_bounds: Rect,
    ) -> EventInvalidation {
        if operation == HeaderSessionOperation::Reorder {
            self.update_reorder_autoscroll_cursor(cursor, table_bounds);
        }
        let snapshot = Arc::clone(&self.column_snapshot);
        let split = self.config.frozen_columns.min(snapshot.column_count());
        let Some(committed_layout) = self.committed_column_layout.clone() else {
            let effects = self.interaction.cancel_all();
            return self.apply_header_interaction_effects(effects);
        };
        let result = match operation {
            HeaderSessionOperation::Resize => self.interaction.update_resize(
                cursor.x,
                &committed_layout,
                snapshot.as_ref(),
                split,
            ),
            HeaderSessionOperation::Reorder => {
                let point = Point::new(
                    cursor.x - table_bounds.left(),
                    cursor.y - table_bounds.top(),
                );
                match self.header_hit_at(point) {
                    Some(hit) => self.interaction.update_reorder(
                        hit.local_x,
                        &hit.target,
                        snapshot.as_ref(),
                        split,
                    ),
                    None => Ok(self.interaction.clear_reorder_drop()),
                }
            }
        };
        self.apply_header_interaction_result(result)
    }

    fn reorder_edge_penetration(&self, cursor: Point) -> Option<f32> {
        const EDGE_ZONE: f32 = 32.0;
        if self.interaction.reorder_segment() != Some(HeaderSegment::Scrolling) {
            return None;
        }
        let header = self.child_bounds[self.scrolling_header_index()];
        if header.width() <= 0.0 || header.height() <= 0.0 || !header.contains(cursor) {
            return None;
        }
        if self
            .header_hit_at(cursor)
            .is_none_or(|hit| hit.target.segment != HeaderSegment::Scrolling)
        {
            return None;
        }
        let left = header.left();
        let right = header.right();
        let signed_penetration = if cursor.x < left + EDGE_ZONE {
            -(left + EDGE_ZONE - cursor.x).min(EDGE_ZONE)
        } else if cursor.x > right - EDGE_ZONE {
            (cursor.x - (right - EDGE_ZONE)).min(EDGE_ZONE)
        } else {
            0.0
        };
        (signed_penetration != 0.0).then_some(signed_penetration)
    }

    fn update_reorder_autoscroll_cursor(&mut self, cursor: Point, table_bounds: Rect) {
        let local = Point::new(
            cursor.x - table_bounds.left(),
            cursor.y - table_bounds.top(),
        );
        if self.reorder_edge_penetration(local).is_none() {
            self.stop_reorder_autoscroll();
            return;
        }
        let last_frame = self.reorder_autoscroll.and_then(|state| state.last_frame);
        self.reorder_autoscroll = Some(ReorderAutoscrollState {
            cursor: local,
            last_frame,
        });
        if let Some(registration) = self.reorder_autoscroll_ticker.as_ref() {
            registration.resume();
        }
    }

    fn stop_reorder_autoscroll(&mut self) {
        self.reorder_autoscroll = None;
        self.pending_reorder_drop_refresh = false;
        if let Some(registration) = self.reorder_autoscroll_ticker.as_ref() {
            registration.pause();
        }
    }

    fn advance_reorder_autoscroll(&mut self, now: Instant) {
        const EDGE_ZONE: f32 = 32.0;
        const MIN_RATE: f32 = 240.0;
        const MAX_RATE: f32 = 2_880.0;
        const NOMINAL_FRAME: Duration = Duration::from_nanos(16_666_667);
        const MAX_FRAME: Duration = Duration::from_millis(50);

        let Some(mut state) = self.reorder_autoscroll else {
            return;
        };
        let Some(signed_penetration) = self.reorder_edge_penetration(state.cursor) else {
            self.stop_reorder_autoscroll();
            return;
        };
        let elapsed = match state.last_frame {
            None => NOMINAL_FRAME,
            Some(previous) => now.checked_duration_since(previous).unwrap_or_default(),
        }
        .min(MAX_FRAME);
        state.last_frame = Some(now);
        self.reorder_autoscroll = Some(state);
        if elapsed.is_zero() {
            return;
        }

        let body_bounds = self.child_bounds[0];
        if body_bounds.width() <= 0.0 || body_bounds.height() <= 0.0 {
            self.stop_reorder_autoscroll();
            return;
        }
        let maximum = MAX_RATE.min(body_bounds.width() * 4.0);
        let minimum = MIN_RATE.min(maximum);
        let rate = minimum + (maximum - minimum) * (signed_penetration.abs() / EDGE_ZONE);
        let delta = (rate * elapsed.as_secs_f32()).copysign(signed_penetration);
        let viewport = Rect::from_xywh(0.0, 0.0, body_bounds.width(), body_bounds.height());
        let target_x = if delta.is_sign_negative() {
            delta
        } else {
            body_bounds.width() + delta
        };
        let target = Rect::from_xywh(target_x, 0.0, 0.0, 0.0);
        let before = self.scrolling_body().viewport_state();
        let reveal = self
            .scrolling_body_mut()
            .scroll_rect_into_view(target, viewport, now);
        if reveal.is_none() || self.scrolling_body().viewport_state() == before {
            self.stop_reorder_autoscroll();
            return;
        }

        self.pending_reorder_drop_refresh = true;
        self.dirty.mark_layout();
    }

    fn refresh_reorder_drop_after_autoscroll(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
    ) {
        if !std::mem::take(&mut self.pending_reorder_drop_refresh) {
            return;
        }
        let Some(state) = self.reorder_autoscroll else {
            return;
        };
        let result = match self.header_hit_at(state.cursor) {
            Some(hit) if hit.target.segment == HeaderSegment::Scrolling => self
                .interaction
                .update_reorder(hit.local_x, &hit.target, snapshot, split),
            _ => Ok(self.interaction.clear_reorder_drop()),
        };
        let _ = self.apply_header_interaction_result(result);
    }

    fn end_header_session(
        &mut self,
        operation: HeaderSessionOperation,
        moved: bool,
        _cursor: Point,
        _table_bounds: Rect,
        action: HeaderSessionEndAction,
    ) -> EventInvalidation {
        if action == HeaderSessionEndAction::Cancel {
            let effects = self.interaction.cancel_all();
            return self.apply_header_interaction_effects(effects);
        }
        let snapshot = Arc::clone(&self.column_snapshot);
        let split = self.config.frozen_columns.min(snapshot.column_count());
        match operation {
            HeaderSessionOperation::Resize => {
                let tokens = Arc::clone(&self.config.intent_tokens);
                let columns = Arc::clone(&self.columns);
                let result = self.interaction.finish_resize(
                    snapshot.as_ref(),
                    split,
                    tokens.as_ref(),
                    move |request| columns.request_resize(request),
                );
                self.apply_header_interaction_result(result)
            }
            HeaderSessionOperation::Reorder if moved => {
                let tokens = Arc::clone(&self.config.intent_tokens);
                let columns = Arc::clone(&self.columns);
                let result = self.interaction.finish_reorder(
                    snapshot.as_ref(),
                    split,
                    tokens.as_ref(),
                    move |request| columns.request_reorder(request),
                );
                self.apply_header_interaction_effects(result)
            }
            HeaderSessionOperation::Reorder => {
                let request = self.interaction.reorder_click_sort_request(
                    snapshot.as_ref(),
                    split,
                    &self.data_snapshot.committed_state().sort,
                    self.config.intent_tokens.as_ref(),
                );
                let effects = self.interaction.cancel_all();
                let mut invalidation = self.apply_header_interaction_effects(effects);
                match request {
                    Ok(Some(request)) => {
                        invalidation = invalidation.union(self.dispatch_sort_request(request));
                    }
                    Ok(None) => {}
                    Err(error) if error.kind == TableErrorKind::InvalidSource => {
                        self.surface_persistent_error(error);
                        invalidation = invalidation
                            .union(EventInvalidation::LAYOUT)
                            .union(EventInvalidation::PAINT);
                    }
                    Err(_) => {}
                }
                invalidation
            }
        }
    }

    fn dispatch_sort_request(
        &mut self,
        request: crate::source::SortRequest<ColumnKey>,
    ) -> EventInvalidation {
        let token = request.token;
        let receipt = self.data.request_sort(request);
        if receipt.token() != token {
            self.surface_persistent_error(TableDataError::invalid(
                "sort source returned a receipt for a different token",
            ));
            return EventInvalidation::LAYOUT.union(EventInvalidation::PAINT);
        }
        // An accepted sort publishes its snapshot when it commits; the table
        // redraws from that change.
        let crate::source::IntentReceipt::Rejected { error, .. } = receipt else {
            return EventInvalidation::NONE;
        };
        tracing::warn!(
            target: "kui_table::sort",
            kind = ?error.kind,
            // Not `message`: the format string below is the event's
            // implicit `message` field.
            reason = %error.message,
            "table sort intent rejected"
        );
        if error.kind != TableErrorKind::InvalidSource {
            return EventInvalidation::NONE;
        }
        self.surface_persistent_error(error);
        EventInvalidation::LAYOUT.union(EventInvalidation::PAINT)
    }

    fn sort_header_at(&mut self, cursor: Point, table_bounds: Rect) -> Option<EventInvalidation> {
        let point = Point::new(
            cursor.x - table_bounds.left(),
            cursor.y - table_bounds.top(),
        );
        let hit = self.header_hit_at(point)?;
        let request = sort_request(
            &hit.target,
            self.column_snapshot.as_ref(),
            &self.data_snapshot.committed_state().sort,
            self.config.intent_tokens.as_ref(),
        );
        match request {
            Ok(Some(request)) => Some(self.dispatch_sort_request(request)),
            Ok(None) => None,
            Err(error) if error.kind == TableErrorKind::InvalidSource => {
                self.surface_persistent_error(error);
                Some(EventInvalidation::LAYOUT.union(EventInvalidation::PAINT))
            }
            Err(_) => None,
        }
    }
}

impl<RowKey, ColumnKey> ModelConfig<RowKey, ColumnKey> {
    fn from_table<CellInput>(table: &Table<CellInput, RowKey, ColumnKey>) -> Self
    where
        CellInput: Send + Sync + 'static,
        RowKey: TableKey,
        ColumnKey: TableKey,
    {
        Self {
            row_height: table.row_height,
            frozen_columns: table.frozen_columns,
            header_height: table.header_height,
            header_body_gap: table.header_body_gap,
            physics: table.physics,
            scrollbar_visibility: table.scrollbar_visibility,
            realization_budget: table.realization_budget,
            actions: crate::table::TableActionCoordinator::new(table.actions.clone()),
            placeholders: crate::table::TablePlaceholderCoordinator::new(
                table.placeholders.clone(),
            ),
            style: table.style,
            intent_tokens: Arc::clone(&table.intent_tokens),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics_probe: table.diagnostics_probe.clone(),
        }
    }

    fn retained_policy_changed(&self, next: &Self) -> bool {
        !self.placeholders.same_kind(&next.placeholders)
    }

    fn same_non_action_inputs(&self, next: &Self) -> bool {
        let same = self.row_height == next.row_height
            && self.frozen_columns == next.frozen_columns
            && self.header_height == next.header_height
            && self.header_body_gap == next.header_body_gap
            && self.physics == next.physics
            && self.scrollbar_visibility == next.scrollbar_visibility
            && self.realization_budget == next.realization_budget
            && self.placeholders.same_kind(&next.placeholders)
            && self.style == next.style;
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            same && match (&self.diagnostics_probe, &next.diagnostics_probe) {
                (Some(current), Some(next)) => current.same_state(next),
                (None, None) => true,
                (Some(_), None) | (None, Some(_)) => false,
            }
        }
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        {
            same
        }
    }

    fn same_effective_inputs(&self, next: &Self) -> bool {
        self.same_non_action_inputs(next)
    }
}

fn same_optional_arc<T: ?Sized>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    }
}

fn project_source_value<T>(state: TableLoadState<T>) -> ProjectedValue<T> {
    match state {
        TableLoadState::Ready(value) => ProjectedValue::Ready(value),
        TableLoadState::Loading => ProjectedValue::Loading,
        TableLoadState::Empty => ProjectedValue::Empty,
        TableLoadState::Stale(value) => ProjectedValue::Stale(value),
        TableLoadState::Error(error) => ProjectedValue::Error(error),
    }
}

fn projected_to_load_state<T: Clone>(value: &ProjectedValue<T>) -> TableLoadState<T> {
    match value {
        ProjectedValue::Ready(value) => TableLoadState::Ready(value.clone()),
        ProjectedValue::Loading => TableLoadState::Loading,
        ProjectedValue::Empty => TableLoadState::Empty,
        ProjectedValue::Stale(value) => TableLoadState::Stale(value.clone()),
        ProjectedValue::Error(error) => TableLoadState::Error(error.clone()),
    }
}

fn duplicate_ready_indices<Key: TableKey>(
    values: &rustc_hash::FxHashMap<TableIndex, ProjectedValue<Key>>,
    ranges: &[AxisRange],
) -> rustc_hash::FxHashSet<TableIndex> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut duplicates = rustc_hash::FxHashSet::default();
    let mut indices = values
        .keys()
        .copied()
        .filter(|index| ranges.iter().any(|range| range.contains(*index)))
        .collect::<smallvec::SmallVec<[TableIndex; 32]>>();
    indices.sort_unstable();
    for index in indices {
        if let Some(ProjectedValue::Ready(key)) = values.get(&index)
            && !seen.insert(key.clone())
        {
            duplicates.insert(index);
        }
    }
    duplicates
}

fn duplicate_column_indices<CellInput, ColumnKey>(
    values: &rustc_hash::FxHashMap<TableIndex, ProjectedColumn<CellInput, ColumnKey>>,
    ranges: &[AxisRange],
) -> rustc_hash::FxHashSet<TableIndex>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    let mut seen = rustc_hash::FxHashSet::default();
    let mut duplicates = rustc_hash::FxHashSet::default();
    for range in ranges {
        let mut index = range.start();
        while index < range.end_exclusive() {
            if let Some(ProjectedColumn {
                key: ProjectedValue::Ready(key),
                ..
            }) = values.get(&index)
                && !seen.insert(key.clone())
            {
                duplicates.insert(index);
            }
            index = index
                .checked_add(1)
                .expect("prepared identity window is representable");
        }
    }
    duplicates
}

fn revisions_after_data<ColumnKey>(
    change: &DataChangeSet<ColumnKey>,
    captured: crate::source::DataRevisions,
) -> bool {
    change.revisions.content > captured.content
        || change.revisions.ordering > captured.ordering
        || change.revisions.universe > captured.universe
}

fn revisions_after_columns<ColumnKey>(
    change: &ColumnChangeSet<ColumnKey>,
    captured: crate::source::ColumnRevisions,
) -> bool {
    change.revisions.content > captured.content
        || change.revisions.order > captured.order
        || change.revisions.schema > captured.schema
        || change.revisions.metrics > captured.metrics
}

fn data_change_is_structural<ColumnKey>(change: &DataChangeKind<ColumnKey>) -> bool {
    matches!(
        change,
        DataChangeKind::Dimensions
            | DataChangeKind::Ordering
            | DataChangeKind::Universe
            | DataChangeKind::Reset
    )
}

fn column_change_is_structural(change: &ColumnChangeKind) -> bool {
    matches!(
        change,
        ColumnChangeKind::Dimensions
            | ColumnChangeKind::Order
            | ColumnChangeKind::Schema
            | ColumnChangeKind::Reset
    )
}

fn translate_data_change<CellInput, ColumnKey>(
    change: &DataChangeSet<ColumnKey>,
    columns: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    retained: &[CellRange],
) -> GridChangeSet
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    if retained.is_empty() {
        return GridChangeSet::none();
    }
    let (rows, column_ranges) = match &change.kind {
        DataChangeKind::Cells {
            rows,
            columns: ChangedColumns::Keys(keys),
        } => {
            let mut ranges = smallvec::SmallVec::<[AxisRange; 4]>::new();
            for key in keys {
                let Some(column) = columns.display_index_of(key) else {
                    return GridChangeSet::reset();
                };
                let Ok(end) = column.checked_add(1) else {
                    return GridChangeSet::reset();
                };
                let Ok(range) = AxisRange::new(column, end) else {
                    return GridChangeSet::reset();
                };
                ranges.push(range);
            }
            (rows.as_slice(), Some(ranges))
        }
        DataChangeKind::Cells {
            rows,
            columns: ChangedColumns::All,
        }
        | DataChangeKind::Rows(rows) => (rows.as_slice(), None),
        DataChangeKind::Dimensions
        | DataChangeKind::Ordering
        | DataChangeKind::Universe
        | DataChangeKind::Reset => return GridChangeSet::reset(),
    };
    let mut translated = GridChangeSet::none();
    for retained_region in retained {
        for row_range in rows {
            let Some(rows) = row_range.intersection(retained_region.rows) else {
                continue;
            };
            if let Some(column_ranges) = &column_ranges {
                for column_range in column_ranges {
                    if let Some(columns) = column_range.intersection(retained_region.columns) {
                        translated.coalesce(
                            &GridChangeSet::from_range(CellRange::new(rows, columns)),
                            16,
                        );
                    }
                }
            } else {
                translated.coalesce(
                    &GridChangeSet::from_range(CellRange::new(rows, retained_region.columns)),
                    16,
                );
            }
        }
    }
    translated
}

fn translate_column_change<ColumnKey>(
    change: &ColumnChangeSet<ColumnKey>,
    retained: &[CellRange],
) -> GridChangeSet {
    match &change.kind {
        ColumnChangeKind::Descriptors(ranges) | ColumnChangeKind::Metrics(ranges) => {
            if retained.is_empty() {
                return GridChangeSet::none();
            }
            let mut translated = GridChangeSet::none();
            for changed in ranges {
                for region in retained {
                    if let Some(columns) = changed.intersection(region.columns) {
                        translated.coalesce(
                            &GridChangeSet::from_range(CellRange::new(region.rows, columns)),
                            16,
                        );
                    }
                }
            }
            translated
        }
        ColumnChangeKind::Dimensions
        | ColumnChangeKind::Order
        | ColumnChangeKind::Schema
        | ColumnChangeKind::Reset => GridChangeSet::reset(),
    }
}

fn clamp_active_cell(
    active: &mut Option<(TableIndex, TableIndex)>,
    row_count: TableIndex,
    column_count: TableIndex,
) {
    let Some((row, column)) = *active else {
        return;
    };
    if row_count == TableIndex::ZERO || column_count == TableIndex::ZERO {
        *active = None;
        return;
    }
    *active = Some((
        row.min(TableIndex::new(row_count.get() - 1)),
        column.min(TableIndex::new(column_count.get() - 1)),
    ));
}

impl TableDemandMotionTracker {
    fn preview(
        &self,
        viewport: &PreparedGridViewport,
        table_viewport: Size,
        column_schema: u64,
        data_source_epoch: u64,
        column_source_epoch: u64,
        timestamp: Instant,
    ) -> Result<(TableDemandMotion, Option<TableDemandMotionSample>), AxisGeometryError> {
        self.preview_axes(
            &viewport.rows,
            &viewport.columns,
            viewport.position,
            viewport.viewport,
            table_viewport,
            column_schema,
            data_source_epoch,
            column_source_epoch,
            timestamp,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn preview_axes(
        &self,
        rows: &kui::composites::AxisExtentSnapshot,
        columns: &kui::composites::AxisExtentSnapshot,
        position: GridPosition,
        viewport: Size,
        table_viewport: Size,
        column_schema: u64,
        data_source_epoch: u64,
        column_source_epoch: u64,
        timestamp: Instant,
    ) -> Result<(TableDemandMotion, Option<TableDemandMotionSample>), AxisGeometryError> {
        if !table_viewport.width.is_finite()
            || !table_viewport.height.is_finite()
            || table_viewport.width <= 0.0
            || table_viewport.height <= 0.0
        {
            return Ok((TableDemandMotion::default(), None));
        }

        let sample = TableDemandMotionSample {
            timestamp,
            rows: position.rows,
            columns: position.columns,
            row_lineage: rows.lineage(),
            column_lineage: columns.lineage(),
            row_version: rows.version(),
            column_version: columns.version(),
            column_schema,
            data_source_epoch,
            column_source_epoch,
        };
        let Some(previous) = self.last else {
            return Ok((TableDemandMotion::default(), Some(sample)));
        };
        if previous.row_lineage != sample.row_lineage
            || previous.column_lineage != sample.column_lineage
            || previous.row_version != sample.row_version
            || previous.column_version != sample.column_version
            || previous.column_schema != sample.column_schema
            || previous.data_source_epoch != sample.data_source_epoch
            || previous.column_source_epoch != sample.column_source_epoch
        {
            return Ok((TableDemandMotion::default(), Some(sample)));
        }
        let Some(elapsed) = timestamp.checked_duration_since(previous.timestamp) else {
            return Ok((TableDemandMotion::default(), Some(sample)));
        };
        let elapsed_seconds = elapsed.as_secs_f64();
        if elapsed_seconds == 0.0 || !elapsed_seconds.is_finite() {
            return Ok((TableDemandMotion::default(), Some(sample)));
        }

        let row_displacement = signed_axis_displacement(rows, previous.rows, position.rows)?;
        let column_displacement =
            signed_axis_displacement(columns, previous.columns, position.columns)?;
        if row_displacement == 0.0 && column_displacement == 0.0 {
            return Ok((TableDemandMotion::default(), None));
        }
        Ok((
            TableDemandMotion {
                rows: axis_demand_motion(
                    row_displacement,
                    elapsed_seconds,
                    f64::from(viewport.height),
                ),
                columns: axis_demand_motion(
                    column_displacement,
                    elapsed_seconds,
                    f64::from(viewport.width),
                ),
            },
            Some(sample),
        ))
    }

    fn commit(&mut self, sample: Option<TableDemandMotionSample>) {
        self.last = sample;
    }

    fn reset(&mut self) {
        self.last = None;
    }
}

fn signed_axis_displacement(
    snapshot: &kui::composites::AxisExtentSnapshot,
    from: AxisPosition,
    to: AxisPosition,
) -> Result<f64, AxisGeometryError> {
    let displacement = snapshot.relative_offset(from, to.leading())? + to.intra_cell();
    if displacement.is_finite() {
        Ok(displacement)
    } else {
        Err(AxisGeometryError::UnrepresentableDistance)
    }
}

fn axis_demand_motion(
    displacement: f64,
    elapsed_seconds: f64,
    viewport_extent: f64,
) -> AxisDemandMotion {
    if displacement == 0.0 || viewport_extent <= 0.0 || !viewport_extent.is_finite() {
        return AxisDemandMotion::default();
    }
    let velocity = displacement / elapsed_seconds;
    if !velocity.is_finite() || velocity == 0.0 {
        return AxisDemandMotion::default();
    }
    let reach = (velocity.abs() * DEMAND_PREDICTION_HORIZON.as_secs_f64())
        .min(viewport_extent)
        .max(0.0);
    if velocity.is_sign_positive() {
        AxisDemandMotion {
            direction: DemandDirection::Positive,
            velocity,
            prediction: AxisWindowPrediction {
                before: 0.0,
                after: reach,
            },
        }
    } else {
        AxisDemandMotion {
            direction: DemandDirection::Negative,
            velocity,
            prediction: AxisWindowPrediction {
                before: reach,
                after: 0.0,
            },
        }
    }
}

fn apply_demand_prediction(
    scrolling: PreparedGridViewport,
    frozen: Option<PreparedGridViewport>,
    motion: TableDemandMotion,
) -> Result<(PreparedGridViewport, Option<PreparedGridViewport>), AxisGeometryError> {
    let scrolling = scrolling.with_prediction(GridWindowPrediction {
        rows: motion.rows.prediction,
        columns: motion.columns.prediction,
    })?;
    let frozen = frozen
        .map(|viewport| {
            viewport.with_prediction(GridWindowPrediction {
                rows: motion.rows.prediction,
                columns: AxisWindowPrediction::default(),
            })
        })
        .transpose()?;
    Ok((scrolling, frozen))
}

fn checked_frame_items(total: &mut u128, additional: u128) {
    *total = total.checked_add(additional).unwrap_or(u128::MAX);
}

fn viewport_body_items(viewport: &PreparedGridViewport, pins: usize) -> u128 {
    u128::from(viewport.window.overscan.rows.len())
        .checked_mul(u128::from(viewport.window.overscan.columns.len()))
        .and_then(|cells| cells.checked_add(pins as u128))
        .unwrap_or(u128::MAX)
}

fn table_axis_error(context: &str, error: AxisGeometryError) -> TableDataError {
    match error {
        AxisGeometryError::RealizationBudgetExceeded { required, limit } => TableDataError::new(
            TableErrorKind::BudgetExceeded,
            format!("{context}: frame requires {required} items but the budget allows {limit}"),
        ),
        _ => TableDataError::invalid(format!("{context}: {error}")),
    }
}

fn demand_windows(
    scrolling: &PreparedGridViewport,
    frozen: Option<&PreparedGridViewport>,
    scrolling_map: ColumnSegmentMap,
    frozen_map: ColumnSegmentMap,
) -> Result<(TableDemandWindow, TableDemandWindow, TableDemandWindow), TableDataError> {
    let visible = demand_tier_regions(
        scrolling.window.visible.rows,
        frozen.map(|prepared| prepared.window.visible.columns),
        scrolling.window.visible.columns,
        frozen_map,
        scrolling_map,
    )?;
    let overscan = demand_tier_regions(
        scrolling.window.overscan.rows,
        frozen.map(|prepared| prepared.window.overscan.columns),
        scrolling.window.overscan.columns,
        frozen_map,
        scrolling_map,
    )?;
    let predicted = demand_tier_regions(
        scrolling.window.predicted.rows,
        frozen.map(|prepared| prepared.window.predicted.columns),
        scrolling.window.predicted.columns,
        frozen_map,
        scrolling_map,
    )?;
    Ok((
        TableDemandWindow::new(DemandPriority::Visible, visible)?,
        TableDemandWindow::new(DemandPriority::Overscan, overscan)?,
        TableDemandWindow::new(DemandPriority::Predicted, predicted)?,
    ))
}

fn projection_axis_ranges(
    scrolling: &PreparedGridViewport,
    frozen: Option<&PreparedGridViewport>,
    scrolling_map: ColumnSegmentMap,
    frozen_map: ColumnSegmentMap,
) -> Result<TableProjectionRanges, TableDataError> {
    let mut columns = smallvec::SmallVec::new();
    if let Some(range) = frozen
        .map(|viewport| viewport.window.predicted.columns)
        .filter(|range| !range.is_empty())
    {
        push_projection_range(
            &mut columns,
            frozen_map
                .range_to_global(range)
                .map_err(segment_geometry_error)?,
        )?;
    }
    if !scrolling.window.predicted.columns.is_empty() {
        push_projection_range(
            &mut columns,
            scrolling_map
                .range_to_global(scrolling.window.predicted.columns)
                .map_err(segment_geometry_error)?,
        )?;
    }
    let mut rows = smallvec::SmallVec::new();
    if !columns.is_empty() && !scrolling.window.predicted.rows.is_empty() {
        rows.push(scrolling.window.predicted.rows);
    }
    Ok(TableProjectionRanges { rows, columns })
}

fn push_projection_range(
    ranges: &mut smallvec::SmallVec<[AxisRange; 3]>,
    range: AxisRange,
) -> Result<(), TableDataError> {
    let Some(previous) = ranges.last_mut() else {
        ranges.push(range);
        return Ok(());
    };
    if previous.end_exclusive() >= range.start() {
        *previous = AxisRange::new(
            previous.start(),
            previous.end_exclusive().max(range.end_exclusive()),
        )
        .map_err(segment_geometry_error)?;
    } else {
        ranges.push(range);
    }
    Ok(())
}

fn include_projection_index(
    ranges: &mut smallvec::SmallVec<[AxisRange; 3]>,
    index: TableIndex,
) -> Result<(), TableDataError> {
    if ranges.iter().any(|range| range.contains(index)) {
        return Ok(());
    }
    let end = index
        .checked_add(1)
        .map_err(|_| TableDataError::invalid("active projection index overflow"))?;
    ranges.push(AxisRange::new(index, end).map_err(segment_geometry_error)?);
    ranges.sort_unstable_by_key(|range| range.start());

    let mut output = 0_usize;
    for input in 0..ranges.len() {
        let current = ranges[input];
        if output != 0 && ranges[output - 1].end_exclusive() >= current.start() {
            let previous = ranges[output - 1];
            ranges[output - 1] = AxisRange::new(
                previous.start(),
                previous.end_exclusive().max(current.end_exclusive()),
            )
            .map_err(segment_geometry_error)?;
        } else {
            ranges[output] = current;
            output += 1;
        }
    }
    ranges.truncate(output);
    Ok(())
}

fn demand_tier_regions(
    rows: AxisRange,
    frozen: Option<AxisRange>,
    scrolling: AxisRange,
    frozen_map: ColumnSegmentMap,
    scrolling_map: ColumnSegmentMap,
) -> Result<smallvec::SmallVec<[CellRange; 3]>, TableDataError> {
    let mut regions = smallvec::SmallVec::new();
    if rows.is_empty() {
        return Ok(regions);
    }
    if let Some(columns) = frozen
        .filter(|range| !range.is_empty())
        .map(|range| frozen_map.range_to_global(range))
        .transpose()
        .map_err(segment_geometry_error)?
    {
        regions.push(CellRange::new(rows, columns));
    }
    if !scrolling.is_empty() {
        let columns = scrolling_map
            .range_to_global(scrolling)
            .map_err(segment_geometry_error)?;
        regions.push(CellRange::new(rows, columns));
    }
    Ok(regions)
}

fn segment_geometry_error(error: AxisGeometryError) -> TableDataError {
    TableDataError::invalid(format!("invalid Table column-segment geometry: {error}"))
}

fn scrolling_local_position(
    segment: ColumnSegmentMap,
    global: AxisPosition,
) -> Result<AxisPosition, AxisGeometryError> {
    let range = segment.global();
    if segment.count() == TableIndex::ZERO || global.leading() > range.end_exclusive() {
        return AxisPosition::new(segment.count(), 0.0);
    }
    if global.leading() < range.start() {
        return Ok(AxisPosition::START);
    }
    if global.leading() == range.end_exclusive() {
        return AxisPosition::new(segment.count(), 0.0);
    }
    segment.position_to_local(global)
}

fn clamp_candidate_anchor(
    snapshot: &kui::composites::AxisExtentSnapshot,
    position: AxisPosition,
) -> AxisPosition {
    if position.leading() > snapshot.count()
        || (position.leading() == snapshot.count() && position.intra_cell() != 0.0)
    {
        AxisPosition::new(snapshot.count(), 0.0)
            .expect("an immutable axis count is a valid end anchor")
    } else {
        position
    }
}

fn fold_row_measurements(measurements: &mut Vec<AxisMeasurement>) -> Result<(), AxisGeometryError> {
    for measurement in measurements.iter() {
        if !measurement.extent.is_finite() {
            return Err(AxisGeometryError::NonFiniteExtent);
        }
        if measurement.extent < 0.0 {
            return Err(AxisGeometryError::NegativeExtent);
        }
        if measurement.extent == 0.0 {
            return Err(AxisGeometryError::ZeroExtent);
        }
    }
    measurements.sort_unstable_by_key(|measurement| measurement.index);
    let mut output = 0;
    for input in 0..measurements.len() {
        if output > 0 && measurements[output - 1].index == measurements[input].index {
            measurements[output - 1].extent = measurements[output - 1]
                .extent
                .max(measurements[input].extent);
        } else {
            measurements.swap(output, input);
            output += 1;
        }
    }
    measurements.truncate(output);
    Ok(())
}

enum RowMetricPublicationFailure {
    Retry,
    Invalid(TableDataError),
}

fn classify_row_metric_publication_failure(
    error: AxisGeometryError,
) -> RowMetricPublicationFailure {
    if error == AxisGeometryError::StaleSnapshot {
        RowMetricPublicationFailure::Retry
    } else {
        RowMetricPublicationFailure::Invalid(TableDataError::invalid(format!(
            "invalid Table row metric publication: {error}"
        )))
    }
}

fn body_intrinsic_measurements<CellInput, RowKey, ColumnKey>(
    measurements: Vec<AxisMeasurement>,
    segment: ColumnSegmentMap,
    frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
) -> Vec<ColumnMeasurement<ColumnKey>>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let mut mapped = Vec::with_capacity(measurements.len());
    for measurement in measurements {
        let Ok(index) = segment.to_global(measurement.index) else {
            continue;
        };
        let Some(ProjectedColumn {
            key: ProjectedValue::Ready(key),
            ..
        }) = frame.columns.get(&index)
        else {
            continue;
        };
        mapped.push(ColumnMeasurement {
            key: key.clone(),
            index,
            extent: measurement.extent,
        });
    }
    mapped
}

fn segment_change_set(
    changes: &GridChangeSet,
    segment: ColumnSegmentMap,
) -> Result<GridChangeSet, TableDataError> {
    if changes.is_reset() {
        return Ok(GridChangeSet::reset());
    }
    let mut projected = GridChangeSet::none();
    for range in changes.ranges() {
        let Some(global_columns) = range.columns.intersection(segment.global()) else {
            continue;
        };
        let local_start = segment
            .to_local(global_columns.start())
            .ok_or_else(|| TableDataError::invalid("segment change start is outside its map"))?;
        let local_end = TableIndex::new(
            global_columns
                .end_exclusive()
                .get()
                .checked_sub(segment.global().start().get())
                .ok_or_else(|| TableDataError::invalid("segment change offset underflow"))?,
        );
        let local_columns =
            AxisRange::new(local_start, local_end).map_err(segment_geometry_error)?;
        projected.coalesce(
            &GridChangeSet::from_range(CellRange::new(range.rows, local_columns)),
            16,
        );
    }
    Ok(projected)
}

fn demand_column_keys<CellInput, ColumnKey>(
    frame: &FrameProjection<CellInput, impl TableKey, ColumnKey>,
    regions: &[CellRange],
) -> Result<Arc<[(TableIndex, ColumnKey)]>, TableDataError>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    let mut keys = Vec::new();
    let mut seen = rustc_hash::FxHashSet::default();
    for region in regions {
        let mut index = region.columns.start();
        while index < region.columns.end_exclusive() {
            if !frame.duplicate_columns.contains(&index)
                && let Some(ProjectedColumn {
                    key: ProjectedValue::Ready(key),
                    ..
                }) = frame.columns.get(&index)
            {
                if !seen.insert((*key).clone()) {
                    return Err(TableDataError::invalid(
                        "duplicate stable column key in demanded projection",
                    ));
                }
                keys.push((index, (*key).clone()));
            }
            index = index
                .checked_add(1)
                .map_err(|_| TableDataError::invalid("demand column index overflow"))?;
        }
    }
    Ok(Arc::from(keys))
}

fn next_demand_epoch(current: u64) -> Result<u64, TableDataError> {
    current
        .checked_add(1)
        .filter(|epoch| *epoch != 0)
        .ok_or_else(|| TableDataError::invalid("Table demand epoch exhausted"))
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
fn note_reconciled_cells<CellInput, RowKey, ColumnKey>(
    model: &mut TypedTableModel<CellInput, RowKey, ColumnKey>,
    changes: &GridChangeSet,
) where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let mut count = 0_u64;
    model.body().visit_realized_cells(|cell, _| {
        if changes.intersects(cell.row, cell.col) {
            count = count
                .checked_add(1)
                .expect("Table reconciled-cell diagnostic exhausted");
        }
    });
    model.diagnostics.reconciled_body_cells = model
        .diagnostics
        .reconciled_body_cells
        .checked_add(count)
        .expect("Table reconciled-cell diagnostic exhausted");
    if changes.is_reset() {
        checked_increment(
            &mut model.diagnostics.full_window_resets,
            "full window resets",
        );
    } else {
        checked_increment(
            &mut model.diagnostics.range_invalidations,
            "range invalidations",
        );
    }
}

#[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
fn note_reconciled_cells<CellInput, RowKey, ColumnKey>(
    _model: &mut TypedTableModel<CellInput, RowKey, ColumnKey>,
    _changes: &GridChangeSet,
) where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
}

fn build_segment_body_grid<RowKey, ColumnKey>(
    config: &ModelConfig<RowKey, ColumnKey>,
    rows: AxisExtents,
    columns: AxisExtents,
    authoritative: bool,
    ctx: &mut BuildContext,
) -> ElementNode
where
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let physics = if authoritative {
        config.physics
    } else {
        ScrollPhysics::disabled()
    };
    let scrollbar_visibility = if authoritative {
        config.scrollbar_visibility
    } else {
        ScrollbarVisibility::Hidden
    };
    let grid = VirtualGrid::new(rows, columns, |_cell| None)
        .realization_budget(config.realization_budget)
        .physics(physics)
        .scroll_input_enabled(authoritative)
        .scrollbar_visibility(scrollbar_visibility)
        .row_measurement_ownership(RowMeasurementOwnership::Parent);
    ElementNode::new(grid.build(ctx))
}

fn safe_uniform_axis(count: TableIndex) -> AxisExtents {
    AxisExtents::uniform(count, 1.0).unwrap_or_else(|_| {
        AxisExtents::uniform(TableIndex::ZERO, 1.0)
            .expect("the framework's empty fallback axis is valid")
    })
}

fn build_initial_table_topology<CellInput, RowKey, ColumnKey>(
    config: &ModelConfig<RowKey, ColumnKey>,
    data_snapshot: &Arc<dyn TableDataSnapshot<CellInput, RowKey, ColumnKey>>,
    column_snapshot: &Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
    ctx: &mut BuildContext,
) -> InitialTableTopology
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let mut initial_error = None;
    let row_axis = config
        .row_height
        .axis(data_snapshot.row_count())
        .unwrap_or_else(|error| {
            initial_error = Some(TableDataError::invalid(format!(
                "invalid initial Table row geometry: {error}"
            )));
            safe_uniform_axis(data_snapshot.row_count())
        });
    let split = config.frozen_columns.min(column_snapshot.column_count());
    let frozen_map = ColumnSegmentMap::new(
        AxisRange::new(TableIndex::ZERO, split).expect("ordered frozen segment"),
    );
    let scrolling_map = ColumnSegmentMap::new(
        AxisRange::new(split, column_snapshot.column_count()).expect("ordered scrolling segment"),
    );
    let global_metrics = column_snapshot.metrics();
    let frozen_axis = ColumnMetricView::new(global_metrics.clone(), frozen_map)
        .into_axis()
        .unwrap_or_else(|error| {
            initial_error = Some(TableDataError::invalid(format!(
                "invalid initial frozen Table geometry: {error}"
            )));
            safe_uniform_axis(frozen_map.count())
        });
    let scrolling_axis = ColumnMetricView::new(global_metrics, scrolling_map)
        .into_axis()
        .unwrap_or_else(|error| {
            initial_error = Some(TableDataError::invalid(format!(
                "invalid initial scrolling Table geometry: {error}"
            )));
            safe_uniform_axis(scrolling_map.count())
        });
    let has_frozen_children = split > TableIndex::ZERO;
    let mut children = vec![build_segment_body_grid(
        config,
        row_axis.clone(),
        scrolling_axis.clone(),
        true,
        ctx,
    )];
    if has_frozen_children {
        children.push(build_segment_body_grid(
            config,
            row_axis.clone(),
            frozen_axis.clone(),
            false,
            ctx,
        ));
    }
    let header_frame = HeaderFrame::new(
        Arc::clone(column_snapshot),
        data_snapshot.committed_state().sort.clone(),
        data_snapshot.revisions(),
    );
    let scrolling_header = HeaderElement::new(
        header_frame.clone(),
        scrolling_map,
        config.header_height as f32,
        config.style,
        ctx,
    )
    .unwrap_or_else(|error| {
        initial_error = Some(error);
        HeaderElement::new(header_frame.clone(), scrolling_map, 0.0, config.style, ctx)
            .expect("zero-height fallback header geometry is valid")
    });
    children.push(ElementNode::new(scrolling_header));
    if has_frozen_children {
        let frozen_header = HeaderElement::new(
            header_frame.clone(),
            frozen_map,
            config.header_height as f32,
            config.style,
            ctx,
        )
        .unwrap_or_else(|error| {
            initial_error = Some(error);
            HeaderElement::new(header_frame, frozen_map, 0.0, config.style, ctx)
                .expect("zero-height fallback header geometry is valid")
        });
        children.push(ElementNode::new(frozen_header));
    }
    InitialTableTopology {
        row_axis,
        children,
        frozen_map,
        scrolling_map,
        applied_frozen_axis: has_frozen_children.then(|| frozen_axis.snapshot()),
        applied_scrolling_axis: scrolling_axis.snapshot(),
        has_frozen_children,
        initial_error,
    }
}

fn body_builder<CellInput, RowKey, ColumnKey>(
    frame: Arc<FrameProjection<CellInput, RowKey, ColumnKey>>,
    data_source: Arc<dyn crate::source::TableDataSource<CellInput, RowKey, ColumnKey>>,
    config: ModelConfig<RowKey, ColumnKey>,
    cell_policies: Arc<RwLock<rustc_hash::FxHashMap<CellVicinity, CellPolicy>>>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))] counters: Arc<
        SourceReadCounters,
    >,
    segment: ColumnSegmentMap,
) -> Arc<dyn Fn(CellVicinity) -> Option<GridCell> + Send + Sync>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    Arc::new(move |local_cell| {
        let cell = CellVicinity {
            row: local_cell.row,
            col: segment.to_global(local_cell.col).ok()?,
        };
        Some(
            BodyCellContext {
                frame: &frame,
                data_source: &data_source,
                config: &config,
                cell_policies: &cell_policies,
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                counters: &counters,
                cell,
            }
            .build(),
        )
    })
}

struct BodyCellContext<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey>
where
    CellInput: Send + Sync + 'static,
{
    frame: &'a FrameProjection<CellInput, RowKey, ColumnKey>,
    data_source: &'a Arc<dyn crate::source::TableDataSource<CellInput, RowKey, ColumnKey>>,
    config: &'a ModelConfig<RowKey, ColumnKey>,
    cell_policies: &'a RwLock<rustc_hash::FxHashMap<CellVicinity, CellPolicy>>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    counters: &'a SourceReadCounters,
    cell: CellVicinity,
}

impl<CellInput, RowKey, ColumnKey> BodyCellContext<'_, CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn placeholder(
        &self,
        row_key: Option<&RowKey>,
        column_key: Option<&ColumnKey>,
        discriminator: PlaceholderDiscriminant,
        error: Option<TableDataError>,
    ) -> GridCell {
        self.cell_policies
            .write()
            .insert(self.cell, CellPolicy::Placeholder);
        placeholder_grid_cell(
            PlaceholderGridCellContext {
                frame: self.frame,
                data_source: self.data_source,
                config: self.config,
                cell: self.cell,
                row_key,
                column_key,
            },
            discriminator,
            error,
        )
    }

    fn build(&self) -> GridCell {
        let row = self.frame.rows.get(&self.cell.row);
        let column = self.frame.columns.get(&self.cell.col);
        let row_key = match row {
            Some(ProjectedValue::Ready(key)) => Some(key),
            _ => None,
        };
        let column_key = match column.map(|column| &column.key) {
            Some(ProjectedValue::Ready(key)) => Some(key),
            _ => None,
        };
        if self.frame.duplicate_rows.contains(&self.cell.row)
            || self.frame.duplicate_columns.contains(&self.cell.col)
        {
            return self.placeholder(
                row_key,
                column_key,
                PlaceholderDiscriminant::DuplicateInvalidSource,
                Some(TableDataError::invalid(
                    "duplicate stable key in retained Table projection",
                )),
            );
        }
        let (Some(row_key), Some(column_key), Some(column)) = (row_key, column_key, column) else {
            let (kind, error) = projection_placeholder(row, column);
            return self.placeholder(row_key, column_key, kind, error);
        };
        let (descriptor, descriptor_stale) = match &column.descriptor {
            ProjectedValue::Ready(descriptor) => (descriptor, false),
            ProjectedValue::Stale(descriptor) => (descriptor, true),
            state => {
                let (kind, error) = projected_value_placeholder(state);
                return self.placeholder(Some(row_key), Some(column_key), kind, error);
            }
        };
        if descriptor.key() != column_key {
            return self.placeholder(
                Some(row_key),
                Some(column_key),
                PlaceholderDiscriminant::DescriptorMismatch,
                Some(TableDataError::invalid(
                    "column key and descriptor key disagree",
                )),
            );
        }
        self.build_ready(row_key, column_key, descriptor, descriptor_stale)
    }

    fn build_ready(
        &self,
        row_key: &RowKey,
        column_key: &ColumnKey,
        descriptor: &Arc<TableColumnDescriptor<CellInput, ColumnKey>>,
        descriptor_stale: bool,
    ) -> GridCell {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.counters.note_cell();
        let (content, content_stale, accessible_value) =
            match self
                .frame
                .data
                .cell(self.cell.row, self.cell.col, column_key)
            {
                TableLoadState::Ready(input) => {
                    let accessible_value = descriptor.cell_accessible_value(input);
                    (
                        descriptor.build_cell(TableCellBuildContext {
                            input,
                            column_key,
                            display_row: self.cell.row,
                            display_column: self.cell.col,
                            is_stale: descriptor_stale,
                        }),
                        descriptor_stale,
                        accessible_value,
                    )
                }
                TableLoadState::Stale(input) => {
                    let accessible_value = descriptor.cell_accessible_value(input);
                    (
                        descriptor.build_cell(TableCellBuildContext {
                            input,
                            column_key,
                            display_row: self.cell.row,
                            display_column: self.cell.col,
                            is_stale: true,
                        }),
                        true,
                        accessible_value,
                    )
                }
                TableLoadState::Loading => {
                    return self.placeholder(
                        Some(row_key),
                        Some(column_key),
                        PlaceholderDiscriminant::Loading,
                        None,
                    );
                }
                TableLoadState::Empty => {
                    return self.placeholder(
                        Some(row_key),
                        Some(column_key),
                        PlaceholderDiscriminant::Empty,
                        None,
                    );
                }
                TableLoadState::Error(error) => {
                    let kind = if error.kind == TableErrorKind::Retryable {
                        PlaceholderDiscriminant::RetryableError
                    } else {
                        PlaceholderDiscriminant::PermanentError
                    };
                    return self.placeholder(Some(row_key), Some(column_key), kind, Some(error));
                }
            };
        let content = if content_stale {
            self.cell_policies
                .write()
                .insert(self.cell, CellPolicy::Stale);
            self.config.placeholders.build_stale(
                crate::table::StaleCellContext {
                    display_row: self.cell.row,
                    display_column: self.cell.col,
                    row_key,
                    column_key,
                },
                content,
            )
        } else {
            self.cell_policies.write().remove(&self.cell);
            content
        };
        let semantics = ready_cell_semantics(
            self.frame,
            self.config,
            self.cell,
            row_key,
            column_key,
            descriptor,
            accessible_value,
        );
        let mut result = GridCell::new(
            GridCellIdentity::new((row_key.clone(), column_key.clone())),
            Box::new(TableCellView::new(content, semantics)),
        );
        if matches!(
            descriptor.width().kind(),
            crate::source::ColumnWidthKind::Intrinsic { .. }
        ) {
            result = result.with_column_intrinsic_measurement();
        }
        result
    }
}

struct BodyCellAction<RowKey, ColumnKey> {
    coordinator: crate::table::TableActionCoordinator<RowKey, ColumnKey>,
    row_key: RowKey,
    column_key: ColumnKey,
    row_header: bool,
}

struct BodyCellSemanticBehavior<RowKey: TableKey, ColumnKey> {
    controller: Option<Arc<crate::selection::TableSelectionController<RowKey>>>,
    revisions: crate::selection::SelectionRevisions,
    known_active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>,
    cell: CellVicinity,
    selected_row_key: Option<RowKey>,
    action: Option<BodyCellAction<RowKey, ColumnKey>>,
}

impl<RowKey, ColumnKey> SemanticBehaviorState for BodyCellSemanticBehavior<RowKey, ColumnKey>
where
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn is_selected(&self) -> bool {
        let Some(controller) = self.controller.as_ref() else {
            return false;
        };
        let snapshot = controller.snapshot();
        let cell_selected = snapshot.cells.revisions == self.revisions
            && snapshot
                .cells
                .regions
                .contains(self.cell.row, self.cell.col);
        let row_selected = self.selected_row_key.as_ref().is_some_and(|key| {
            snapshot
                .rows
                .contains_key(self.revisions.data_universe, key)
        }) || snapshot
            .rows
            .contains_index(self.revisions.data_ordering, self.cell.row);
        cell_selected || row_selected
    }

    fn is_active(&self) -> bool {
        *self.known_active.lock() == Some((self.cell.row, self.cell.col))
    }

    fn is_action_available(&self) -> bool {
        self.action
            .as_ref()
            .is_some_and(|action| action.coordinator.available(action.row_header))
    }

    fn invoke_action(&self) -> bool {
        self.action.as_ref().is_some_and(|action| {
            action.coordinator.dispatch(
                action.row_key.clone(),
                action.column_key.clone(),
                self.cell.row,
                self.cell.col,
                action.row_header,
                Modifiers::default(),
            )
        })
    }
}

fn body_cell_semantic_behavior<CellInput, RowKey, ColumnKey>(
    frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
    cell: CellVicinity,
    selected_row_key: Option<RowKey>,
    action: Option<BodyCellAction<RowKey, ColumnKey>>,
) -> SemanticBehavior
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    SemanticBehavior::new(BodyCellSemanticBehavior {
        controller: frame.selection.clone(),
        revisions: frame.selection_revisions,
        known_active: Arc::clone(&frame.known_active),
        cell,
        selected_row_key,
        action,
    })
}

fn ready_cell_semantics<CellInput, RowKey, ColumnKey>(
    frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
    config: &ModelConfig<RowKey, ColumnKey>,
    cell: CellVicinity,
    row_key: &RowKey,
    column_key: &ColumnKey,
    descriptor: &TableColumnDescriptor<CellInput, ColumnKey>,
    value: Arc<str>,
) -> TableCellSemantics
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let row_header = descriptor.capabilities().row_header;
    let role = if row_header {
        AccessibilityRole::RowHeader
    } else {
        AccessibilityRole::Cell
    };
    let behavior = body_cell_semantic_behavior(
        frame,
        cell,
        Some(row_key.clone()),
        Some(BodyCellAction {
            coordinator: config.actions.clone(),
            row_key: row_key.clone(),
            column_key: column_key.clone(),
            row_header,
        }),
    );
    TableCellSemantics {
        role,
        row: cell.row,
        column: cell.col,
        label: descriptor.shared_accessible_label(),
        value,
        sort: None,
        capability_value: None,
        behavior: Some(behavior),
    }
}

fn map_builder_to_segment(
    builder: Arc<dyn Fn(CellVicinity) -> Option<GridCell> + Send + Sync>,
    segment: ColumnSegmentMap,
) -> Arc<dyn Fn(CellVicinity) -> Option<GridCell> + Send + Sync> {
    Arc::new(move |local| {
        let global = CellVicinity {
            row: local.row,
            col: segment.to_global(local.col).ok()?,
        };
        builder(global)
    })
}

fn projection_placeholder<CellInput, RowKey, ColumnKey>(
    row: Option<&ProjectedValue<RowKey>>,
    column: Option<&ProjectedColumn<CellInput, ColumnKey>>,
) -> (PlaceholderDiscriminant, Option<TableDataError>)
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    if let Some(row) = row
        && !matches!(row, ProjectedValue::Ready(_))
    {
        return projected_value_placeholder(row);
    }
    if let Some(column) = column
        && !matches!(column.key, ProjectedValue::Ready(_))
    {
        return projected_value_placeholder(&column.key);
    }
    (
        PlaceholderDiscriminant::UnavailableKey,
        Some(TableDataError::invalid(
            "source key is unavailable in the retained projection",
        )),
    )
}

fn projected_value_placeholder<T>(
    value: &ProjectedValue<T>,
) -> (PlaceholderDiscriminant, Option<TableDataError>) {
    match value {
        ProjectedValue::Loading => (PlaceholderDiscriminant::Loading, None),
        ProjectedValue::Empty => (PlaceholderDiscriminant::Empty, None),
        ProjectedValue::Stale(_) => (
            PlaceholderDiscriminant::StaleKey,
            Some(TableDataError::invalid("stable source key is stale")),
        ),
        ProjectedValue::Error(error) => {
            let kind = if error.kind == TableErrorKind::Retryable {
                PlaceholderDiscriminant::RetryableError
            } else {
                PlaceholderDiscriminant::PermanentError
            };
            (kind, Some(error.clone()))
        }
        ProjectedValue::Ready(_) => (
            PlaceholderDiscriminant::UnavailableKey,
            Some(TableDataError::invalid("source projection is incomplete")),
        ),
    }
}

struct PlaceholderGridCellContext<'a, CellInput, RowKey: TableKey, ColumnKey: TableKey>
where
    CellInput: Send + Sync + 'static,
{
    frame: &'a FrameProjection<CellInput, RowKey, ColumnKey>,
    data_source: &'a Arc<dyn crate::source::TableDataSource<CellInput, RowKey, ColumnKey>>,
    config: &'a ModelConfig<RowKey, ColumnKey>,
    cell: CellVicinity,
    row_key: Option<&'a RowKey>,
    column_key: Option<&'a ColumnKey>,
}

fn placeholder_grid_cell<CellInput, RowKey, ColumnKey>(
    context: PlaceholderGridCellContext<'_, CellInput, RowKey, ColumnKey>,
    discriminator: PlaceholderDiscriminant,
    error: Option<TableDataError>,
) -> GridCell
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let PlaceholderGridCellContext {
        frame,
        data_source,
        config,
        cell,
        row_key,
        column_key,
    } = context;
    let accessible_state: Arc<str> = match discriminator {
        PlaceholderDiscriminant::Loading => Arc::from("Loading"),
        PlaceholderDiscriminant::Empty => Arc::from("Empty"),
        PlaceholderDiscriminant::RetryableError | PlaceholderDiscriminant::PermanentError => {
            error.as_ref().map_or_else(
                || Arc::from("Unavailable"),
                |error| Arc::clone(&error.message),
            )
        }
        PlaceholderDiscriminant::UnavailableKey => Arc::from("Unavailable key"),
        PlaceholderDiscriminant::DuplicateInvalidSource => Arc::from("Duplicate key"),
        PlaceholderDiscriminant::DescriptorMismatch => Arc::from("Invalid column"),
        PlaceholderDiscriminant::StaleKey => Arc::from("Stale key"),
    };
    let placeholder_view = match discriminator {
        PlaceholderDiscriminant::Loading => {
            config.placeholders.build_state(TablePlaceholderContext {
                display_row: cell.row,
                display_column: cell.col,
                row_key,
                column_key,
                kind: TablePlaceholderKind::Loading,
            })
        }
        PlaceholderDiscriminant::Empty => {
            config.placeholders.build_state(TablePlaceholderContext {
                display_row: cell.row,
                display_column: cell.col,
                row_key,
                column_key,
                kind: TablePlaceholderKind::Empty,
            })
        }
        PlaceholderDiscriminant::RetryableError => {
            let error = error.unwrap_or_else(|| TableDataError::retryable("retryable cell error"));
            if let Some(column_key) = column_key {
                let retry = retry_handle(frame, data_source, config, cell, column_key);
                config.placeholders.build_state(TablePlaceholderContext {
                    display_row: cell.row,
                    display_column: cell.col,
                    row_key,
                    column_key: Some(column_key),
                    kind: TablePlaceholderKind::RetryableError {
                        error: &error,
                        retry,
                    },
                })
            } else {
                config.placeholders.build_state(TablePlaceholderContext {
                    display_row: cell.row,
                    display_column: cell.col,
                    row_key,
                    column_key: None,
                    kind: TablePlaceholderKind::PermanentError { error: &error },
                })
            }
        }
        PlaceholderDiscriminant::PermanentError
        | PlaceholderDiscriminant::UnavailableKey
        | PlaceholderDiscriminant::DuplicateInvalidSource
        | PlaceholderDiscriminant::DescriptorMismatch
        | PlaceholderDiscriminant::StaleKey => {
            let error = error.unwrap_or_else(|| TableDataError::invalid("invalid table cell"));
            config.placeholders.build_state(TablePlaceholderContext {
                display_row: cell.row,
                display_column: cell.col,
                row_key,
                column_key,
                kind: TablePlaceholderKind::PermanentError { error: &error },
            })
        }
    };
    let (role, label) = frame
        .columns
        .get(&cell.col)
        .and_then(|column| match &column.descriptor {
            ProjectedValue::Ready(descriptor) | ProjectedValue::Stale(descriptor) => Some((
                if descriptor.capabilities().row_header {
                    AccessibilityRole::RowHeader
                } else {
                    AccessibilityRole::Cell
                },
                descriptor.shared_accessible_label(),
            )),
            ProjectedValue::Loading | ProjectedValue::Empty | ProjectedValue::Error(_) => None,
        })
        .unwrap_or_else(|| (AccessibilityRole::Cell, Arc::clone(&accessible_state)));
    let semantics = TableCellSemantics {
        role,
        row: cell.row,
        column: cell.col,
        label,
        value: accessible_state,
        sort: None,
        capability_value: None,
        behavior: Some(body_cell_semantic_behavior(
            frame,
            cell,
            row_key.cloned(),
            None,
        )),
    };
    GridCell::new(
        GridCellIdentity::new(PlaceholderIdentity::new(
            frame.data_revisions,
            frame.column_revisions,
            cell,
            discriminator,
        )),
        Box::new(TableCellView::new(placeholder_view, semantics)),
    )
}

fn retry_handle<CellInput, RowKey, ColumnKey>(
    frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
    data_source: &Arc<dyn crate::source::TableDataSource<CellInput, RowKey, ColumnKey>>,
    config: &ModelConfig<RowKey, ColumnKey>,
    cell: CellVicinity,
    column_key: &ColumnKey,
) -> TableRetryHandle
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    let tokens = Arc::clone(&config.intent_tokens);
    let data_source = Arc::clone(data_source);
    let column_key = column_key.clone();
    let data_generation = frame.data.demand_generation();
    let row_end = cell
        .row
        .checked_add(1)
        .expect("realized source row has a successor");
    let row = AxisRange::new(cell.row, row_end).expect("one-row retry range is valid");
    TableRetryHandle {
        tokens,
        invoke: Arc::new(move |token| {
            data_source.retry(TableRetryRequest {
                token,
                data_generation,
                rows: smallvec::smallvec![row],
                columns: ChangedColumns::Keys(smallvec::smallvec![column_key.clone()]),
            })
        }),
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum PlaceholderDiscriminant {
    Loading,
    Empty,
    RetryableError,
    PermanentError,
    UnavailableKey,
    DuplicateInvalidSource,
    DescriptorMismatch,
    StaleKey,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct PlaceholderIdentity {
    data_ordering: u64,
    data_universe: u64,
    column_order: u64,
    column_schema: u64,
    row: TableIndex,
    column: TableIndex,
    kind: PlaceholderDiscriminant,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TablePresentationErrorIdentity {
    data_ordering: u64,
    data_universe: u64,
    column_order: u64,
    column_schema: u64,
    row: TableIndex,
    column: TableIndex,
    kind: u8,
    message: Arc<str>,
}

fn table_error_kind_discriminant(kind: &TableErrorKind) -> u8 {
    match kind {
        TableErrorKind::Retryable => 0,
        TableErrorKind::Permanent => 1,
        TableErrorKind::InvalidSource => 2,
        TableErrorKind::StaleIntent => 3,
        TableErrorKind::BudgetExceeded => 4,
        TableErrorKind::WouldBlock => 5,
    }
}

fn presentation_error_builder<RowKey, ColumnKey>(
    error: TableDataError,
    data: crate::source::DataRevisions,
    columns: crate::source::ColumnRevisions,
    config: ModelConfig<RowKey, ColumnKey>,
) -> Arc<dyn Fn(CellVicinity) -> Option<GridCell> + Send + Sync>
where
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    Arc::new(move |cell| {
        let content = config.placeholders.build_state(TablePlaceholderContext {
            display_row: cell.row,
            display_column: cell.col,
            row_key: None,
            column_key: None,
            kind: TablePlaceholderKind::PermanentError { error: &error },
        });
        let semantics = TableCellSemantics {
            role: AccessibilityRole::Cell,
            row: cell.row,
            column: cell.col,
            label: Arc::from("Unavailable cell"),
            value: Arc::clone(&error.message),
            sort: None,
            capability_value: None,
            behavior: None,
        };
        Some(GridCell::new(
            GridCellIdentity::new(TablePresentationErrorIdentity {
                data_ordering: data.ordering,
                data_universe: data.universe,
                column_order: columns.order,
                column_schema: columns.schema,
                row: cell.row,
                column: cell.col,
                kind: table_error_kind_discriminant(&error.kind),
                message: Arc::clone(&error.message),
            }),
            Box::new(TableCellView::new(content, semantics)),
        ))
    })
}

impl PlaceholderIdentity {
    fn new(
        data: crate::source::DataRevisions,
        columns: crate::source::ColumnRevisions,
        cell: CellVicinity,
        kind: PlaceholderDiscriminant,
    ) -> Self {
        Self {
            data_ordering: data.ordering,
            data_universe: data.universe,
            column_order: columns.order,
            column_schema: columns.schema,
            row: cell.row,
            column: cell.col,
            kind,
        }
    }
}

impl<CellInput, RowKey, ColumnKey> TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn present_layout_error(&mut self, geometry: TableLayoutGeometry, ctx: &mut LayoutCtx) -> Size {
        self.layout_error_presentation(
            geometry.constraints,
            geometry.body_size,
            geometry.header_offset,
            geometry.width,
            geometry.height,
            ctx,
        )
    }

    fn resolve_candidate_row_axis(
        &self,
        row_count: TableIndex,
    ) -> Result<(Option<AxisExtents>, AxisExtents), TableDataError> {
        let replacement = (self.row_axis.snapshot().count() != row_count
            || self.applied_row_height != self.config.row_height)
            .then(|| self.config.row_height.axis(row_count))
            .transpose()
            .map_err(|error| {
                TableDataError::invalid(format!("invalid Table row-axis geometry: {error}"))
            })?;
        let candidate = replacement.clone().unwrap_or_else(|| self.row_axis.clone());
        Ok((replacement, candidate))
    }

    fn resolve_layout_sources(
        &mut self,
        geometry: TableLayoutGeometry,
        now: Instant,
    ) -> Result<TableLayoutSources<CellInput, RowKey, ColumnKey>, CapturedLayoutError> {
        let data = self.data.snapshot();
        let columns = self.columns.snapshot();
        let data_revisions = data.revisions();
        let column_revisions = columns.revisions();
        self.reconcile_selection_revisions(&data, &columns);
        self.synchronize_bound_selection_active(crate::selection::SelectionRevisions {
            data_ordering: data_revisions.ordering,
            data_universe: data_revisions.universe,
            column_order: column_revisions.order,
            column_schema: column_revisions.schema,
        });
        let resolved = (|| -> Result<_, TableDataError> {
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            checked_increment(
                &mut self.diagnostics.column_layout_snapshot_reads,
                "column layout snapshot reads",
            );
            let committed_layout = columns.layout_for(f64::from(geometry.body_size.width))?;
            let split = self.config.frozen_columns.min(columns.column_count());
            let relevant_metrics = std::mem::take(&mut self.pending_operation_metrics_relevant);
            let observation = self.interaction.observe_columns(
                columns.as_ref(),
                split,
                &committed_layout,
                relevant_metrics,
            );
            let _ = self.apply_header_interaction_result(observation);
            self.advance_reorder_autoscroll(now);
            self.advance_selection_autoscroll(now);
            if self.presentation_error.is_some()
                && self.presentation_error_recovery == PresentationErrorRecovery::Persistent
            {
                return Err(self
                    .presentation_error
                    .clone()
                    .expect("persistent presentation error was checked"));
            }
            self.committed_column_layout = Some(committed_layout.clone());
            let preview_key =
                self.interaction
                    .resize_preview()
                    .map(|preview| ResizePreviewGeometryKey {
                        column: preview.key.clone(),
                        observed_index: preview.observed_index,
                        width_bits: preview.width.to_bits(),
                    });
            let column_layout = self
                .interaction
                .resize_preview()
                .map_or(committed_layout, |preview| preview.layout.clone());
            let axes = self
                .column_axes_cache
                .resolve(
                    self.pending.active_column_epoch(),
                    &column_layout,
                    split,
                    preview_key,
                )
                .map_err(|error| {
                    TableDataError::invalid(format!("invalid Table segment-axis geometry: {error}"))
                })?
                .clone();
            let frozen_extent = column_layout
                .metrics
                .extent_for_range(axes.frozen_map.global())
                .map_err(|error| {
                    TableDataError::invalid(format!("invalid frozen Table extent: {error}"))
                })?;
            if !frozen_extent.is_finite() || frozen_extent < 0.0 {
                return Err(TableDataError::invalid(
                    "frozen Table extent is not finite and nonnegative",
                ));
            }
            let frozen_width = frozen_extent.min(f64::from(geometry.body_size.width)) as f32;
            let scrolling_body_size = Size::new(
                (geometry.body_size.width - frozen_width).max(0.0),
                geometry.body_size.height,
            );
            let frozen_body_size = Size::new(frozen_width, geometry.body_size.height);
            let previous_global_columns = self
                .scrolling_map
                .position_to_global(self.scrolling_body().position().columns)
                .map_err(|error| {
                    TableDataError::invalid(format!(
                        "retained Table position is outside its scrolling segment: {error}"
                    ))
                })?;
            let (replacement_row_axis, candidate_row_axis) =
                self.resolve_candidate_row_axis(data.row_count())?;
            let candidate_rows = clamp_candidate_anchor(
                &candidate_row_axis.snapshot(),
                self.scrolling_body().position().rows,
            );
            let candidate_columns =
                scrolling_local_position(axes.scrolling_map, previous_global_columns)
                    .map_err(segment_geometry_error)?;
            Ok(TableLayoutSources {
                data,
                columns,
                data_revisions,
                column_revisions,
                axes,
                split,
                frozen_width,
                scrolling_body_size,
                frozen_body_size,
                replacement_row_axis,
                candidate_row_axis,
                candidate_rows,
                candidate_columns,
            })
        })();
        resolved.map_err(|error| CapturedLayoutError {
            error,
            data_revisions,
            column_revisions,
        })
    }

    fn prepare_table_adoption(
        &self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        ctx: &mut LayoutCtx,
    ) -> Result<PreparedTableAdoption, TableDataError> {
        let topology = self.prepare_frozen_topology(
            &sources.axes,
            sources.candidate_row_axis.clone(),
            &sources.data,
            &sources.columns,
            ctx,
        )?;
        let scrolling = self
            .scrolling_body()
            .prepare_axis_adoption_at(
                sources.candidate_row_axis.clone(),
                sources.axes.scrolling.clone(),
                GridPosition {
                    rows: sources.candidate_rows,
                    columns: sources.candidate_columns,
                },
                sources.scrolling_body_size,
                ctx.animation_time(),
            )
            .map_err(|error| {
                table_axis_error("invalid candidate scrolling Table geometry", error)
            })?;
        let candidate_scrolling = scrolling.viewport().clone();
        let frozen = if sources.split > TableIndex::ZERO {
            let grid = match &topology {
                PreparedFrozenTopology::Unchanged => self
                    .frozen_body()
                    .expect("unchanged frozen topology retains its body"),
                PreparedFrozenTopology::Add { body, .. } => body
                    .as_element()
                    .as_any()
                    .downcast_ref::<VirtualGridElement>()
                    .expect("prepared Table frozen body must be a VirtualGridElement"),
                PreparedFrozenTopology::Remove => {
                    unreachable!("a non-empty split cannot remove frozen topology")
                }
            };
            Some(
                grid.prepare_axis_adoption_at(
                    sources.candidate_row_axis.clone(),
                    sources.axes.frozen.clone(),
                    GridPosition {
                        rows: candidate_scrolling.position.rows,
                        columns: AxisPosition::START,
                    },
                    sources.frozen_body_size,
                    ctx.animation_time(),
                )
                .map_err(|error| {
                    table_axis_error("invalid candidate frozen Table geometry", error)
                })?,
            )
        } else {
            None
        };
        let candidate_frozen = frozen.as_ref().map(|adoption| adoption.viewport().clone());
        self.preflight_table_realization(
            &candidate_scrolling,
            candidate_frozen.as_ref(),
            sources.axes.scrolling_map,
            sources.axes.frozen_map,
            sources.columns.as_ref(),
        )?;
        Ok(PreparedTableAdoption {
            topology,
            scrolling,
            frozen,
            candidate_scrolling,
            candidate_frozen,
        })
    }

    fn commit_table_adoption(
        &mut self,
        mut prepared: PreparedTableAdoption,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        ctx: &mut LayoutCtx,
    ) -> Result<(PreparedGridViewport, Option<PreparedGridViewport>), TableDataError> {
        let result = match (&mut prepared.topology, prepared.frozen) {
            (PreparedFrozenTopology::Add { body, .. }, Some(frozen_adoption)) => {
                let frozen = body
                    .as_element_mut()
                    .as_any_mut()
                    .downcast_mut::<VirtualGridElement>()
                    .expect("prepared Table frozen body must be a VirtualGridElement");
                self.scrolling_body_mut()
                    .adopt_prepared_axis_pair(prepared.scrolling, Some((frozen, frozen_adoption)))
            }
            (PreparedFrozenTopology::Unchanged, Some(frozen_adoption)) => {
                let (scrolling, frozen) = self.body_pair_mut();
                scrolling.adopt_prepared_axis_pair(
                    prepared.scrolling,
                    Some((
                        frozen.expect("unchanged frozen topology retains its body"),
                        frozen_adoption,
                    )),
                )
            }
            (PreparedFrozenTopology::Unchanged | PreparedFrozenTopology::Remove, None) => self
                .scrolling_body_mut()
                .adopt_prepared_axis_pair(prepared.scrolling, None),
            _ => unreachable!("prepared frozen topology and adoption must agree"),
        };
        result.map_err(|error| {
            table_axis_error("candidate Table axis transaction became stale", error)
        })?;
        self.commit_frozen_topology(prepared.topology, ctx);
        if let Some(replacement) = &sources.replacement_row_axis {
            self.row_axis = replacement.clone();
            self.applied_row_height = self.config.row_height;
        }
        self.commit_segment_maps(sources);
        Ok((prepared.candidate_scrolling, prepared.candidate_frozen))
    }

    fn commit_segment_maps(&mut self, sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>) {
        if self.scrolling_map != sources.axes.scrolling_map {
            let effects = self.interaction.cancel_all();
            let _ = self.apply_header_interaction_effects(effects);
            self.scrolling_header_mut().clear_pins();
            self.scrolling_header_mut().set_drop_indicator(None);
            if let Some(header) = self.frozen_header_mut() {
                header.clear_pins();
                header.set_drop_indicator(None);
            }
        }
        self.frozen_map = sources.axes.frozen_map;
        self.scrolling_map = sources.axes.scrolling_map;
        self.applied_scrolling_axis = sources.axes.scrolling.snapshot();
        self.applied_frozen_axis = self
            .has_frozen_children
            .then(|| sources.axes.frozen.snapshot());
    }

    fn preflight_table_realization(
        &self,
        scrolling: &PreparedGridViewport,
        frozen: Option<&PreparedGridViewport>,
        scrolling_map: ColumnSegmentMap,
        frozen_map: ColumnSegmentMap,
        columns: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    ) -> Result<TableProjectionRanges, TableDataError> {
        let active_segment = self.active_pin_target.and_then(|target| {
            if target.row >= scrolling.rows.count() || target.col >= columns.column_count() {
                return None;
            }
            if frozen.is_some() && frozen_map.to_local(target.col).is_some() {
                Some(HeaderSegment::Frozen)
            } else if scrolling_map.to_local(target.col).is_some() {
                Some(HeaderSegment::Scrolling)
            } else {
                None
            }
        });
        let active_header_key = self.active_pin_target.and_then(|target| {
            let TableLoadState::Ready(key) = columns.column_key(target.col) else {
                return None;
            };
            let TableLoadState::Ready(descriptor) = columns.descriptor(target.col) else {
                return None;
            };
            (descriptor.key() == &key).then_some(key)
        });

        let mut scrolling_body_pins = self.scrolling_body().pinned_count();
        let mut frozen_body_pins = self
            .frozen_body()
            .map_or(0, VirtualGridElement::pinned_count);
        if let Some(pin) = self.active_body_pin.as_ref() {
            match pin.segment {
                HeaderSegment::Scrolling => {
                    scrolling_body_pins = scrolling_body_pins.saturating_sub(1);
                }
                HeaderSegment::Frozen => {
                    frozen_body_pins = frozen_body_pins.saturating_sub(1);
                }
            }
        }
        match active_segment {
            Some(HeaderSegment::Scrolling) => {
                scrolling_body_pins = scrolling_body_pins.saturating_add(1);
            }
            Some(HeaderSegment::Frozen) => {
                frozen_body_pins = frozen_body_pins.saturating_add(1);
            }
            None => {}
        }

        let mut required = 0_u128;
        checked_frame_items(
            &mut required,
            viewport_body_items(scrolling, scrolling_body_pins),
        );
        let _ = demand_windows(scrolling, frozen, scrolling_map, frozen_map)?;
        let mut projection = projection_axis_ranges(scrolling, frozen, scrolling_map, frozen_map)?;
        if active_segment.is_some()
            && let Some(target) = self.active_pin_target
        {
            include_projection_index(&mut projection.rows, target.row)?;
            include_projection_index(&mut projection.columns, target.col)?;
        }
        for range in &projection.rows {
            checked_frame_items(&mut required, u128::from(range.len()));
        }
        for range in &projection.columns {
            checked_frame_items(&mut required, u128::from(range.len()));
        }
        checked_frame_items(
            &mut required,
            u128::from(scrolling.window.predicted.columns.len()),
        );
        let header_pins_survive = self.scrolling_map == scrolling_map
            && self.frozen_map == frozen_map
            && self.has_frozen_children == frozen.is_some();
        let scrolling_active_key = (active_segment == Some(HeaderSegment::Scrolling))
            .then_some(active_header_key.as_ref())
            .flatten();
        let frozen_active_key = (active_segment == Some(HeaderSegment::Frozen))
            .then_some(active_header_key.as_ref())
            .flatten();
        checked_frame_items(
            &mut required,
            if header_pins_survive {
                self.scrolling_header()
                    .prospective_active_pin_count(scrolling_active_key) as u128
            } else {
                usize::from(scrolling_active_key.is_some()) as u128
            },
        );
        if let Some(frozen_viewport) = frozen {
            checked_frame_items(
                &mut required,
                viewport_body_items(frozen_viewport, frozen_body_pins),
            );
            checked_frame_items(
                &mut required,
                u128::from(frozen_viewport.window.predicted.columns.len()),
            );
            checked_frame_items(
                &mut required,
                if header_pins_survive {
                    self.frozen_header().map_or_else(
                        || usize::from(frozen_active_key.is_some()),
                        |header| header.prospective_active_pin_count(frozen_active_key),
                    ) as u128
                } else {
                    usize::from(frozen_active_key.is_some()) as u128
                },
            );
        }
        self.config
            .realization_budget
            .authorize_items(required)
            .map_err(|error| table_axis_error("Table realization budget exceeded", error))?;
        Ok(projection)
    }

    fn advance_table_viewports(
        &mut self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        candidate_scrolling: PreparedGridViewport,
        candidate_frozen: Option<PreparedGridViewport>,
        allows_geometry_recovery: bool,
        ctx: &mut LayoutCtx,
    ) -> Result<AdoptedTableViewports, TableDataError> {
        self.scrolling_body_mut()
            .advance_layout_authority(BoxConstraints::tight(sources.scrolling_body_size), ctx);
        let authoritative = self.scrolling_body().viewport_state();
        if let Some(frozen) = self.frozen_body_mut() {
            let mirror = GridViewportState {
                position: GridPosition {
                    rows: authoritative.position.rows,
                    columns: AxisPosition::START,
                },
                local_displacement: Point::new(0.0, authoritative.local_displacement.y),
            };
            if frozen.viewport_state() != mirror {
                frozen
                    .set_synchronized_viewport_state(mirror)
                    .map_err(|error| {
                        TableDataError::invalid(format!("invalid frozen Table row mirror: {error}"))
                    })?;
            }
        }
        let authority_moved = authoritative.position != candidate_scrolling.position;
        let scrolling = if authority_moved {
            self.scrolling_body()
                .prepare_viewport(sources.scrolling_body_size, ctx.animation_time())
                .map_err(|error| {
                    table_axis_error("invalid authoritative Table viewport geometry", error)
                })?
        } else {
            candidate_scrolling
        };
        let frozen = if authority_moved {
            self.frozen_body()
                .map(|grid| {
                    grid.prepare_viewport(sources.frozen_body_size, ctx.animation_time())
                        .map_err(|error| {
                            table_axis_error(
                                "invalid authoritative frozen Table viewport geometry",
                                error,
                            )
                        })
                })
                .transpose()?
        } else {
            candidate_frozen
        };
        let table_viewport = Size::new(
            sources.frozen_body_size.width + sources.scrolling_body_size.width,
            sources.scrolling_body_size.height,
        );
        let (motion, motion_sample) = self
            .demand_motion
            .preview(
                &scrolling,
                table_viewport,
                sources.column_revisions.schema,
                self.pending.active_data_epoch(),
                self.pending.active_column_epoch(),
                ctx.animation_time(),
            )
            .map_err(|error| {
                TableDataError::invalid(format!("invalid Table demand motion geometry: {error}"))
            })?;
        let (scrolling, frozen) =
            apply_demand_prediction(scrolling, frozen, motion).map_err(|error| {
                TableDataError::invalid(format!(
                    "invalid Table predictive viewport geometry: {error}"
                ))
            })?;
        let projection = self.preflight_table_realization(
            &scrolling,
            frozen.as_ref(),
            self.scrolling_map,
            self.frozen_map,
            sources.columns.as_ref(),
        )?;
        self.scrolling_body_mut()
            .set_prepared_viewport(scrolling.clone())
            .map_err(|error| {
                table_axis_error("scrolling Table viewport changed before adoption", error)
            })?;
        if let Some(candidate) = frozen.clone()
            && let Some(grid) = self.frozen_body_mut()
        {
            grid.set_prepared_viewport(candidate).map_err(|error| {
                table_axis_error("frozen Table viewport changed before adoption", error)
            })?;
        }
        let demand = demand_windows(
            &scrolling,
            frozen.as_ref(),
            self.scrolling_map,
            self.frozen_map,
        )?;
        if allows_geometry_recovery {
            self.clear_recovered_geometry_error();
        }
        Ok(AdoptedTableViewports {
            scrolling,
            frozen,
            demand,
            projection,
            motion,
            motion_sample,
        })
    }

    fn install_body_builders(
        &mut self,
        frame: &Arc<FrameProjection<CellInput, RowKey, ColumnKey>>,
    ) {
        let scrolling = body_builder(
            Arc::clone(frame),
            Arc::clone(&self.data),
            self.config.clone(),
            Arc::clone(&self.cell_policies),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            Arc::clone(&self.read_counters),
            self.scrolling_map,
        );
        self.scrolling_body_mut().set_cell_builder(scrolling);
        if self.has_frozen_children {
            let frozen = body_builder(
                Arc::clone(frame),
                Arc::clone(&self.data),
                self.config.clone(),
                Arc::clone(&self.cell_policies),
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                Arc::clone(&self.read_counters),
                self.frozen_map,
            );
            self.frozen_body_mut()
                .expect("frozen topology has a body")
                .set_cell_builder(frozen);
        }
    }

    fn install_header_frame(
        &mut self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        frame: &FrameProjection<CellInput, RowKey, ColumnKey>,
        scrolling: &PreparedGridViewport,
        frozen: Option<&PreparedGridViewport>,
    ) -> Result<(), TableDataError> {
        let mut ready_key_owners = HeaderReadyKeyOwners::from_projected(
            frame.columns.iter().filter_map(|(index, column)| {
                let ProjectedValue::Ready(key) = &column.key else {
                    return None;
                };
                Some((key.clone(), *index))
            }),
        );
        self.scrolling_header()
            .append_pinned_ready_key_owners(sources.columns.as_ref(), &mut ready_key_owners);
        if let Some(header) = self.frozen_header() {
            header.append_pinned_ready_key_owners(sources.columns.as_ref(), &mut ready_key_owners);
        }
        let ready_key_owners = Arc::new(ready_key_owners);
        let projection = Arc::new(
            frame
                .columns
                .iter()
                .map(|(index, column)| {
                    (
                        *index,
                        HeaderProjectedColumn::from_states(
                            projected_to_load_state(&column.key),
                            projected_to_load_state(&column.descriptor),
                        ),
                    )
                })
                .collect(),
        );
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        let observer: Arc<dyn Fn() + Send + Sync> = {
            let counters = Arc::clone(&self.read_counters);
            Arc::new(move || counters.note_descriptor())
        };
        let action_data = Arc::clone(&self.data);
        let action_columns = Arc::clone(&sources.columns);
        let action_sort = sources.data.committed_state().sort.clone();
        let action_tokens = Arc::clone(&self.config.intent_tokens);
        let frozen_count = self
            .config
            .frozen_columns
            .min(sources.columns.column_count());
        self.header_accessibility
            .set_action(Arc::new(move |key, global_column, capabilities| {
                let target = HeaderOperationTarget {
                    key,
                    global_column,
                    segment: if global_column < frozen_count {
                        HeaderSegment::Frozen
                    } else {
                        HeaderSegment::Scrolling
                    },
                    capabilities,
                    bounds: Rect::ZERO,
                };
                let Ok(Some(request)) = sort_request(
                    &target,
                    action_columns.as_ref(),
                    &action_sort,
                    action_tokens.as_ref(),
                ) else {
                    return false;
                };
                let token = request.token;
                action_data.request_sort(request).token() == token
            }));
        let header_frame = HeaderFrame::new(
            Arc::clone(&sources.columns),
            sources.data.committed_state().sort.clone(),
            sources.data_revisions,
        )
        .with_ready_key_owners(ready_key_owners);
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        let header_frame = header_frame.with_projection(projection, observer);
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let header_frame = header_frame.with_projection(projection);
        let header_frame = header_frame.with_accessibility(self.header_accessibility.clone());
        let scrolling_map = self.scrolling_map;
        self.scrolling_header_mut()
            .set_frame(header_frame.clone(), scrolling_map);
        self.scrolling_header_mut()
            .set_viewport(scrolling.column_axis())?;
        let frozen_map = self.frozen_map;
        if let (Some(header), Some(viewport)) = (self.frozen_header_mut(), frozen) {
            header.set_frame(header_frame, frozen_map);
            header.set_viewport(viewport.column_axis())?;
        }
        Ok(())
    }

    fn prepare_table_frame(
        &mut self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        viewports: &AdoptedTableViewports,
        ctx: &mut LayoutCtx,
    ) -> Result<Arc<FrameProjection<CellInput, RowKey, ColumnKey>>, TableDataError> {
        let previously_applied_data = self.data_snapshot.revisions();
        let previously_applied_columns = self.column_snapshot.revisions();
        self.data_snapshot = Arc::clone(&sources.data);
        self.column_snapshot = Arc::clone(&sources.columns);
        self.reconcile_selection_revisions(&sources.data, &sources.columns);
        if self.selection.is_some() {
            self.synchronize_bound_selection_active(self.selection_revisions());
        } else {
            clamp_active_cell(
                &mut self.active_cell,
                sources.data.row_count(),
                sources.columns.column_count(),
            );
            self.active_pin_target = self
                .active_cell
                .map(|(row, col)| CellVicinity::new(row, col));
        }
        if let Some(error) = self.pending.drain_error() {
            self.surface_persistent_error(error);
        }
        if let Some(error) = self.presentation_error.clone() {
            return Err(error);
        }
        let content_update = self.drain_source_changes(
            &sources.data,
            &sources.columns,
            previously_applied_data,
            previously_applied_columns,
        );
        if self.selection.is_some() {
            self.synchronize_bound_selection_active(self.selection_revisions());
        } else {
            self.active_pin_target = self
                .active_cell
                .map(|(row, col)| CellVicinity::new(row, col));
        }
        let frame = self.prepare_frame_projection(
            Arc::clone(&sources.data),
            Arc::clone(&sources.columns),
            &viewports.projection.rows,
            &viewports.projection.columns,
            viewports.demand.2.regions(),
        );
        self.install_body_builders(&frame);
        if let Err(error) = self.install_header_frame(
            sources,
            &frame,
            &viewports.scrolling,
            viewports.frozen.as_ref(),
        ) {
            self.surface_snapshot_error(
                error.clone(),
                sources.data_revisions,
                sources.column_revisions,
            );
            return Err(error);
        }
        if let Err(error) = self.refresh_active_pins(&frame) {
            let error = table_axis_error("active Table pin failed", error);
            self.surface_snapshot_error(
                error.clone(),
                sources.data_revisions,
                sources.column_revisions,
            );
            return Err(error);
        }
        if let Some(changes) = content_update
            && let Err(error) = self.apply_body_content_update(changes, ctx)
        {
            self.surface_persistent_error(error.clone());
            return Err(error);
        }
        Ok(frame)
    }

    fn layout_table_children(
        &mut self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        geometry: TableLayoutGeometry,
        ctx: &mut LayoutCtx,
    ) -> Result<TableChildLayout, TableDataError> {
        ctx.mark_needs_layout(self.scrolling_body().element_id());
        let scrolling_body = ctx.layout_child(
            &mut self.children[0],
            BoxConstraints::tight(sources.scrolling_body_size),
            true,
        );
        let frozen_body = if let Some(index) = self.frozen_body_index() {
            let id = self.frozen_body().expect("frozen body exists").element_id();
            ctx.mark_needs_layout(id);
            Some(ctx.layout_child(
                &mut self.children[index],
                BoxConstraints::tight(sources.frozen_body_size),
                true,
            ))
        } else {
            None
        };
        let scrolling_header_index = self.scrolling_header_index();
        ctx.mark_needs_layout(self.scrolling_header().element_id());
        let scrolling_header = ctx.layout_child(
            &mut self.children[scrolling_header_index],
            BoxConstraints::tight(Size::new(
                sources.scrolling_body_size.width,
                geometry.header_height,
            )),
            true,
        );
        let frozen_header = if let Some(index) = self.frozen_header_index() {
            let id = self
                .frozen_header()
                .expect("frozen header exists")
                .element_id();
            ctx.mark_needs_layout(id);
            Some(ctx.layout_child(
                &mut self.children[index],
                BoxConstraints::tight(Size::new(
                    sources.frozen_body_size.width,
                    geometry.header_height,
                )),
                true,
            ))
        } else {
            None
        };
        let header_error = self
            .scrolling_header_mut()
            .take_error()
            .or_else(|| self.frozen_header_mut().and_then(HeaderElement::take_error));
        if let Some(error) = header_error {
            self.surface_persistent_error(error.clone());
            return Err(error);
        }
        Ok(TableChildLayout {
            scrolling_body,
            frozen_body,
            scrolling_header_index,
            scrolling_header,
            frozen_header,
        })
    }

    fn publish_row_measurements(&mut self) -> Result<Option<AxisMetricUpdate>, TableDataError> {
        let mut measurements = self.scrolling_body_mut().take_row_measurements();
        if let Some(frozen) = self.frozen_body_mut() {
            measurements.extend(frozen.take_row_measurements());
        }
        fold_row_measurements(&mut measurements).map_err(|error| {
            TableDataError::invalid(format!("invalid Table row measurement: {error}"))
        })?;
        if measurements.is_empty() {
            return Ok(None);
        }
        let update = self
            .row_axis
            .snapshot()
            .applying_measurements(self.body().position().rows, &measurements)
            .map_err(|error| {
                TableDataError::invalid(format!("invalid Table row metric update: {error}"))
            })?;
        self.publish_row_metric_update(update)
    }

    fn publish_row_metric_update(
        &mut self,
        update: AxisMetricUpdate,
    ) -> Result<Option<AxisMetricUpdate>, TableDataError> {
        match self.row_axis.publish(update.extents.clone()) {
            Ok(()) => {
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                {
                    checked_increment(
                        &mut self.diagnostics.row_metric_publications,
                        "row metric publications",
                    );
                    checked_increment(
                        &mut self.diagnostics.sparse_metric_updates,
                        "sparse metric updates",
                    );
                    if update.anchor_prefix_delta != 0.0 {
                        checked_increment(
                            &mut self.diagnostics.anchor_corrections,
                            "anchor corrections",
                        );
                    }
                }
                Ok(Some(update))
            }
            Err(error) => match classify_row_metric_publication_failure(error) {
                RowMetricPublicationFailure::Retry => {
                    if let Some(registry) = self
                        .mount_ctx
                        .as_ref()
                        .and_then(MountContext::dirty_registry)
                    {
                        registry.record_layout_changed(self.owner_id);
                        registry
                            .mark_dirty_with_kind(self.owner_id, kui::component::DirtyKind::Paint);
                    }
                    Ok(None)
                }
                RowMetricPublicationFailure::Invalid(error) => Err(error),
            },
        }
    }

    fn adopt_measured_row_snapshot(
        &mut self,
        update: &AxisMetricUpdate,
    ) -> Result<(), TableDataError> {
        let rows = update.extents.clone();
        self.scrolling_body_mut()
            .accept_parent_row_snapshot(rows.clone(), update.corrected_anchor)
            .map_err(|error| {
                TableDataError::invalid(format!("invalid published Table row geometry: {error}"))
            })?;
        if let Some(frozen) = self.frozen_body_mut() {
            frozen
                .accept_parent_row_snapshot(rows, update.corrected_anchor)
                .map_err(|error| {
                    TableDataError::invalid(format!(
                        "invalid published frozen Table row geometry: {error}"
                    ))
                })?;
        }
        let authoritative = self.scrolling_body().viewport_state();
        if let Some(frozen) = self.frozen_body_mut() {
            frozen
                .set_synchronized_viewport_state(GridViewportState {
                    position: GridPosition {
                        rows: authoritative.position.rows,
                        columns: AxisPosition::START,
                    },
                    local_displacement: Point::new(0.0, authoritative.local_displacement.y),
                })
                .map_err(|error| {
                    TableDataError::invalid(format!(
                        "invalid measured frozen Table row mirror: {error}"
                    ))
                })?;
        }
        Ok(())
    }

    fn prepare_measured_viewports(
        &self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        ctx: &LayoutCtx,
    ) -> Result<AdoptedTableViewports, TableDataError> {
        let scrolling = self
            .scrolling_body()
            .prepare_viewport(sources.scrolling_body_size, ctx.animation_time())
            .map_err(|error| table_axis_error("invalid measured Table viewport geometry", error))?;
        let frozen = self
            .frozen_body()
            .map(|grid| {
                grid.prepare_viewport(sources.frozen_body_size, ctx.animation_time())
                    .map_err(|error| {
                        table_axis_error("invalid measured frozen Table viewport geometry", error)
                    })
            })
            .transpose()?;
        let table_viewport = Size::new(
            sources.frozen_body_size.width + sources.scrolling_body_size.width,
            sources.scrolling_body_size.height,
        );
        let (motion, motion_sample) = self
            .demand_motion
            .preview(
                &scrolling,
                table_viewport,
                sources.column_revisions.schema,
                self.pending.active_data_epoch(),
                self.pending.active_column_epoch(),
                ctx.animation_time(),
            )
            .map_err(|error| {
                TableDataError::invalid(format!(
                    "invalid measured Table demand motion geometry: {error}"
                ))
            })?;
        let (scrolling, frozen) =
            apply_demand_prediction(scrolling, frozen, motion).map_err(|error| {
                TableDataError::invalid(format!(
                    "invalid measured Table predictive geometry: {error}"
                ))
            })?;
        let projection = self.preflight_table_realization(
            &scrolling,
            frozen.as_ref(),
            self.scrolling_map,
            self.frozen_map,
            sources.columns.as_ref(),
        )?;
        let demand = demand_windows(
            &scrolling,
            frozen.as_ref(),
            self.scrolling_map,
            self.frozen_map,
        )?;
        Ok(AdoptedTableViewports {
            scrolling,
            frozen,
            demand,
            projection,
            motion,
            motion_sample,
        })
    }

    fn restretch_measured_rows(
        &mut self,
        sources: &TableLayoutSources<CellInput, RowKey, ColumnKey>,
        viewports: &AdoptedTableViewports,
        ctx: &mut LayoutCtx,
    ) -> Result<Arc<FrameProjection<CellInput, RowKey, ColumnKey>>, TableDataError> {
        let frame = self.prepare_frame_projection(
            Arc::clone(&sources.data),
            Arc::clone(&sources.columns),
            &viewports.projection.rows,
            &viewports.projection.columns,
            viewports.demand.2.regions(),
        );
        self.install_body_builders(&frame);
        self.scrolling_body_mut()
            .set_prepared_viewport(viewports.scrolling.clone())
            .map_err(|error| {
                table_axis_error("measured Table viewport changed before adoption", error)
            })?;
        if let Some(candidate) = viewports.frozen.clone()
            && let Some(frozen) = self.frozen_body_mut()
        {
            frozen.set_prepared_viewport(candidate).map_err(|error| {
                table_axis_error(
                    "measured frozen Table viewport changed before adoption",
                    error,
                )
            })?;
        }
        ctx.mark_needs_layout(self.scrolling_body().element_id());
        let _ = ctx.layout_child(
            &mut self.children[0],
            BoxConstraints::tight(sources.scrolling_body_size),
            true,
        );
        if let Some(index) = self.frozen_body_index() {
            ctx.mark_needs_layout(self.frozen_body().expect("frozen body exists").element_id());
            let _ = ctx.layout_child(
                &mut self.children[index],
                BoxConstraints::tight(sources.frozen_body_size),
                true,
            );
        }
        let _ = self.scrolling_body_mut().take_row_measurements();
        if let Some(frozen) = self.frozen_body_mut() {
            let _ = frozen.take_row_measurements();
        }
        Ok(frame)
    }

    fn finish_successful_layout(
        &mut self,
        geometry: TableLayoutGeometry,
        frozen_width: f32,
        child_layout: TableChildLayout,
    ) -> Size {
        self.child_bounds[0] = Rect::new(
            Point::new(frozen_width, geometry.header_offset),
            child_layout.scrolling_body,
        );
        if let (Some(index), Some(size)) = (self.frozen_body_index(), child_layout.frozen_body) {
            self.child_bounds[index] = Rect::new(Point::new(0.0, geometry.header_offset), size);
        }
        self.child_bounds[child_layout.scrolling_header_index] =
            Rect::new(Point::new(frozen_width, 0.0), child_layout.scrolling_header);
        if let (Some(index), Some(size)) = (self.frozen_header_index(), child_layout.frozen_header)
        {
            self.child_bounds[index] = Rect::new(Point::ZERO, size);
        }
        self.finish_layout(geometry.constraints, geometry.width, geometry.height)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn current_diagnostics_snapshot(&self) -> TableDiagnosticsSnapshot {
        let mut diagnostics = self.diagnostics;
        diagnostics.pinned_body_cells = self.scrolling_body().pinned_count() as u64
            + self
                .frozen_body()
                .map_or(0, |body| body.pinned_count() as u64);
        diagnostics.pinned_headers = self.scrolling_header().pinned_count() as u64
            + self
                .frozen_header()
                .map_or(0, |header| header.pinned_count() as u64);
        diagnostics.selection_regions = self.selection_render_regions.load(Ordering::Relaxed);
        diagnostics.selection_paint_quads = self.selection_render_quads.load(Ordering::Relaxed);
        let axis_queries = self.published_axis_query_diagnostics.load();
        diagnostics.row_axis_range_sum_lookups = axis_queries.row;
        diagnostics.column_axis_range_sum_lookups = axis_queries.column;
        diagnostics
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn checkpoint_axis_queries(&self, layout: bool) -> (u64, u64) {
        let row = self.row_axis.snapshot();
        let published = {
            let mut diagnostics = self.axis_query_diagnostics.lock();
            let (row_queries, column_queries) = diagnostics.checkpoint(
                &row,
                &self.applied_scrolling_axis,
                self.applied_frozen_axis.as_ref(),
            );
            if layout {
                diagnostics.publish_layout(row_queries, column_queries)
            } else {
                diagnostics.publish_render(row_queries, column_queries)
            }
        };
        let result = (published.row, published.column);
        self.published_axis_query_diagnostics
            .store(Arc::new(published));
        result
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn publish_current_diagnostics(&self) {
        if let Some(probe) = &self.config.diagnostics_probe {
            probe.publish(self.current_diagnostics_snapshot());
        }
    }
}

impl<CellInput, RowKey, ColumnKey> Element for TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let geometry = TableLayoutGeometry::new(&self.config, constraints);
        let sources = match self.resolve_layout_sources(geometry, ctx.animation_time()) {
            Ok(sources) => sources,
            Err(captured) => {
                self.surface_snapshot_error(
                    captured.error,
                    captured.data_revisions,
                    captured.column_revisions,
                );
                return self.present_layout_error(geometry, ctx);
            }
        };
        let prepared_adoption = match self.prepare_table_adoption(&sources, ctx) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.surface_snapshot_error(
                    error,
                    sources.data_revisions,
                    sources.column_revisions,
                );
                return self.present_layout_error(geometry, ctx);
            }
        };
        let (candidate_prepared, candidate_frozen_prepared) =
            match self.commit_table_adoption(prepared_adoption, &sources, ctx) {
                Ok(prepared) => prepared,
                Err(error) => {
                    self.surface_snapshot_error(
                        error,
                        sources.data_revisions,
                        sources.column_revisions,
                    );
                    return self.present_layout_error(geometry, ctx);
                }
            };
        let data = Arc::clone(&sources.data);
        let data_revisions = sources.data_revisions;
        let column_revisions = sources.column_revisions;
        let frozen_width = sources.frozen_width;
        let viewports = match self.advance_table_viewports(
            &sources,
            candidate_prepared,
            candidate_frozen_prepared,
            geometry.width > 0.0 && geometry.height > 0.0,
            ctx,
        ) {
            Ok(viewports) => viewports,
            Err(error) => {
                self.surface_snapshot_error(error, data_revisions, column_revisions);
                return self.present_layout_error(geometry, ctx);
            }
        };
        let mut frame = match self.prepare_table_frame(&sources, &viewports, ctx) {
            Ok(frame) => frame,
            Err(_) => {
                return self.present_layout_error(geometry, ctx);
            }
        };
        let mut motion = viewports.motion;
        let mut motion_sample = viewports.motion_sample;
        let mut demand = viewports.demand;

        let child_layout = match self.layout_table_children(&sources, geometry, ctx) {
            Ok(layout) => layout,
            Err(_) => {
                return self.present_layout_error(geometry, ctx);
            }
        };
        self.refresh_reorder_drop_after_autoscroll(sources.columns.as_ref(), sources.split);
        let row_update = match self.publish_row_measurements() {
            Ok(update) => update,
            Err(error) => {
                self.surface_snapshot_error(error, data_revisions, column_revisions);
                return self.present_layout_error(geometry, ctx);
            }
        };
        if let Some(update) = row_update {
            let measured = self
                .adopt_measured_row_snapshot(&update)
                .and_then(|()| self.prepare_measured_viewports(&sources, ctx));
            let measured = match measured {
                Ok(viewports) => viewports,
                Err(error) => {
                    self.surface_snapshot_error(error, data_revisions, column_revisions);
                    return self.present_layout_error(geometry, ctx);
                }
            };
            frame = match self.restretch_measured_rows(&sources, &measured, ctx) {
                Ok(frame) => frame,
                Err(error) => {
                    self.surface_snapshot_error(error, data_revisions, column_revisions);
                    return self.present_layout_error(geometry, ctx);
                }
            };
            motion = measured.motion;
            motion_sample = measured.motion_sample;
            demand = measured.demand;
        }
        // Submit intrinsic widths only after the optional row-metric
        // restretch. Reports now describe the final geometry painted in this
        // frame rather than the superseded first body layout.
        if let Err(error) = self.submit_intrinsic_column_measurements(&frame) {
            self.surface_persistent_error(error);
            return self.present_layout_error(geometry, ctx);
        }
        if let Err(error) = self.publish_demand(&data, demand.0, demand.1, demand.2, motion, &frame)
        {
            self.surface_persistent_error(error);
            self.schedule_error_presentation();
            return self.present_layout_error(geometry, ctx);
        }
        self.demand_motion.commit(motion_sample);
        self.finish_successful_layout(geometry, frozen_width, child_layout)
    }

    fn observes_descendant_layout(&self) -> bool {
        true
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.budget_blocked() {
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            {
                self.selection_render_regions.store(0, Ordering::Relaxed);
                self.selection_render_quads.store(0, Ordering::Relaxed);
            }
            let bounds = Rect::new(Point::ZERO, size);
            ctx.draw_rect(
                bounds,
                &BoxStyle::new().fill(self.config.style.header_background_color()),
            );
            let border = self.config.style.header_border_extent().max(0.0);
            if border > 0.0 {
                let style = BoxStyle::new().fill(self.config.style.header_border_color());
                ctx.draw_rect(Rect::from_xywh(0.0, 0.0, size.width, border), &style);
                ctx.draw_rect(
                    Rect::from_xywh(0.0, (size.height - border).max(0.0), size.width, border),
                    &style,
                );
                ctx.draw_rect(Rect::from_xywh(0.0, 0.0, border, size.height), &style);
                ctx.draw_rect(
                    Rect::from_xywh((size.width - border).max(0.0), 0.0, border, size.height),
                    &style,
                );
            }
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            {
                self.checkpoint_axis_queries(false);
                self.publish_current_diagnostics();
            }
            return;
        }
        let (_selection_regions, selection_bands) = self.selection_paint_bands();
        let selection_color = self.config.style.selection_highlight_color();
        let mut selection_quads = 0_u64;
        if !selection_color.is_transparent() {
            let style = BoxStyle::new().fill(selection_color);
            for band in selection_bands {
                if let Some(rect) = self.selection_band_rect(band) {
                    ctx.draw_rect(rect, &style);
                    selection_quads = selection_quads.saturating_add(1);
                }
            }
        }
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.selection_render_regions
                .store(_selection_regions as u64, Ordering::Relaxed);
            self.selection_render_quads
                .store(selection_quads, Ordering::Relaxed);
        }
        if let Some(hover) = self.hovered_row_rect(size.width)
            && let Some(body) = self.child_bounds.first()
        {
            ctx.push_clip(Rect::from_xywh(0.0, body.top(), size.width, body.height()));
            ctx.draw_rect(
                hover,
                &BoxStyle::new().fill(self.config.style.row_hover_color()),
            );
            ctx.pop_clip();
        }
        for (child, bounds) in self.children.iter().zip(self.child_bounds.iter()) {
            if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
                continue;
            }
            ctx.push_transform(Transform2D::from_translation(bounds.origin));
            child.render_culled(ctx, bounds.size);
            ctx.pop_transform();
        }
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.checkpoint_axis_queries(false);
            self.publish_current_diagnostics();
        }
    }

    fn render_culled(&self, ctx: &mut RenderContext, size: Size) {
        let bounds = ctx.transform_rect(Rect::new(Point::ZERO, size));
        if ctx.should_render(bounds) {
            ctx.record_cull(true);
            self.render(ctx, size);
        } else {
            ctx.record_cull(false);
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            {
                self.checkpoint_axis_queries(false);
                self.publish_current_diagnostics();
            }
        }
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if let Some(slot) = self.child_bounds.get_mut(index) {
            *slot = bounds;
        }
    }

    fn element_id(&self) -> ElementId {
        self.owner_id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn participates_in_hit_testing(&self) -> bool {
        // Header children may be purely visual (for example Text), so the
        // Table itself is the retained interactive surface that resolves a
        // typed header candidate. Body descendants still win as the deeper
        // hit target and Table ignores non-header pointer presses.
        !self.budget_blocked()
    }

    fn participates_in_pointer_signals(&self) -> bool {
        // This is the fallback scroll surface for the input-disabled frozen
        // body and both headers. Over the scrolling body, its deeper SCROLL
        // entry handles first and the leaf-to-root walk never invokes Table.
        !self.budget_blocked()
    }

    fn hit_test_transparent(&self) -> bool {
        self.budget_blocked()
    }

    fn cursor_style_at(&self, local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        if self.budget_blocked() {
            return None;
        }
        self.row_at_table_point(local_pos)
            .map(|_| CursorStyle::Pointer)
    }
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
fn checked_increment(counter: &mut u64, label: &'static str) {
    *counter = counter
        .checked_add(1)
        .unwrap_or_else(|| panic!("Table diagnostic counter exhausted: {label}"));
}

impl<CellInput, RowKey, ColumnKey> EventHandler for TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        if let InputEvent::Keyboard { event, .. } = event {
            return self.handle_keyboard_event(event);
        }
        // Purely visual header content leaves Table itself as the target;
        // interactive header descendants put Table in the capture phase.
        // A single dispatch invokes only one of those routes for this element.
        self.on_capture(event, ctx, bounds)
    }

    fn on_capture(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::PointerEntered { x, y, .. } => {
                let local = Point::new(*x - bounds.left(), *y - bounds.top());
                let row = self.row_at_table_point(local);
                return EventOutcome::ignored().with_invalidation(self.update_hovered_row(row));
            }
            InputEvent::MouseLeft { .. } => {
                return EventOutcome::ignored().with_invalidation(self.update_hovered_row(None));
            }
            _ => {}
        }
        let InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        let cursor = Point::new(*x, *y);
        if !bounds.contains(cursor) {
            return EventOutcome::ignored();
        }
        let Some((session, invalidation)) = self.begin_header_session(cursor, bounds) else {
            return EventOutcome::ignored();
        };
        if ctx.request_session(session) {
            return EventOutcome::handled().with_invalidation(invalidation);
        }
        // A copied/stale event context cannot acquire host ownership. Undo the
        // local pin/preview immediately so no session-like state survives
        // without a host that can deliver terminal cleanup.
        let effects = self.interaction.cancel_all();
        let rollback = self.apply_header_interaction_effects(effects);
        EventOutcome::ignored().with_invalidation(invalidation.union(rollback))
    }

    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        match gesture {
            Gesture::Press {
                button: MouseButton::Left,
                modifiers,
                phase: kui::gesture::PressPhase::Started,
                position,
                ..
            } if self.interaction.is_idle() => {
                let local = Point::new(position.x - bounds.left(), position.y - bounds.top());
                let Some(cell) = self.body_cell_at_table_point(local) else {
                    return EventOutcome::ignored();
                };
                let state = self.selection_pointer_state(cell, *modifiers);
                let Some(effects) = self.interaction.begin_body_press(state.clone()) else {
                    return EventOutcome::ignored();
                };
                let mut invalidation = self.apply_header_interaction_effects(effects);
                let session = PointerSession::cooperative(
                    kui::gesture::PointerId::mouse_button(MouseButton::Left),
                    self.owner_id,
                    *position,
                    Box::new(BodyPointerSession::<CellInput, RowKey, ColumnKey>::new(
                        *position,
                    )),
                );
                if !ctx.request_session(session) {
                    invalidation = invalidation.union(self.end_selection_session());
                    return EventOutcome::ignored().with_invalidation(invalidation);
                }
                // Remain unhandled so the raw press reaches a deeper
                // interactive descendant. Session election then retains the
                // deepest request and externally cancels this pending Table
                // press. An ordinary cell has no competing request, so this
                // cooperative Table session survives through Tap/drag.
                EventOutcome::ignored().with_invalidation(invalidation)
            }
            Gesture::Tap {
                button: MouseButton::Left,
                position,
                count,
                ..
            } => {
                if let Some(state) = self.interaction.finish_body_tap(self.selection_revisions()) {
                    let selected = self.publish_pointer_selection(&state);
                    self.refresh_active_pins_from_current_frame();
                    let _ = self.dispatch_cell_or_row_action(state.pressed, state.modifiers);
                    let invalidation = if selected {
                        EventInvalidation::PAINT.union(EventInvalidation::ACCESSIBILITY)
                    } else {
                        EventInvalidation::ACCESSIBILITY
                    };
                    return EventOutcome::focus(self.owner_id).with_invalidation(invalidation);
                }
                if !self.interaction.is_idle() {
                    return EventOutcome::ignored();
                }
                if *count != 1 {
                    let table_point =
                        Point::new(position.x - bounds.left(), position.y - bounds.top());
                    return if self
                        .header_hit_at(table_point)
                        .is_some_and(|hit| hit.target.capabilities.sortable)
                    {
                        // Consume the higher-count header gesture without an
                        // action so the host's unconsumed-double degradation
                        // cannot replay it as another single-tap sort.
                        EventOutcome::handled()
                    } else {
                        EventOutcome::ignored()
                    };
                }
                let Some(invalidation) = self.sort_header_at(*position, bounds) else {
                    return EventOutcome::ignored();
                };
                EventOutcome::handled().with_invalidation(invalidation)
            }
            Gesture::Drag {
                phase: kui::gesture::DragPhase::Cancelled,
                ..
            } => EventOutcome::ignored().with_invalidation(self.end_selection_session()),
            Gesture::Press { .. }
            | Gesture::Tap { .. }
            | Gesture::Drag { .. }
            | Gesture::LongPress { .. } => EventOutcome::ignored(),
        }
    }

    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        // Stateless pointer signals walk deepest-to-root and stop at the first
        // handler. Therefore this fallback runs only when the hit descendant
        // was a header or the input-disabled frozen grid; a signal already
        // handled by the authoritative scrolling grid never reaches Table.
        let scrolling_bounds = self.child_bounds[0];
        self.scrolling_body_mut()
            .on_pointer_signal(event, scrolling_bounds)
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        // The stateful pointer-gesture path uses the same deepest-to-root
        // fallback rule, so forwarding cannot apply one pan twice.
        let scrolling_bounds = self.child_bounds[0];
        self.scrolling_body_mut()
            .on_pointer_gesture(event, scrolling_bounds)
    }

    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        let scrolling_bounds = self.child_bounds[0];
        self.scrolling_body_mut()
            .on_scroll_key(event, timestamp, scrolling_bounds)
    }

    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal> {
        if self.budget_blocked() {
            return None;
        }
        // A frozen/header descendant shares the authoritative row axis but
        // must never move it horizontally. Project only its vertical span
        // into the scrolling viewport. This remains valid when every column
        // is frozen and the scrolling viewport has zero width.
        let vertical_target = Rect::from_xywh(
            viewport_bounds.left(),
            target_bounds.top(),
            0.0,
            target_bounds.height(),
        );
        self.scrolling_body_mut()
            .scroll_rect_into_view(vertical_target, viewport_bounds, timestamp)
    }
}

impl<CellInput, RowKey, ColumnKey> Lifecycle for TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained.clone());
        // Autoscroll keep-alives: endless Layout-lane registrations on this
        // table, because the autoscroll advances inside `layout()`. Each
        // firing re-lays the table's relayout boundary, never the whole tree
        // (PERF-06). They stay paused until a drag reaches an edge.
        let reorder = ctx
            .on_frame(Lane::Layout, Activity::Essential, |_| ControlFlow::Continue)
            .endless();
        reorder.pause();
        self.reorder_autoscroll_ticker = Some(reorder);
        let selection = ctx
            .on_frame(Lane::Layout, Activity::Essential, |_| ControlFlow::Continue)
            .endless();
        selection.pause();
        self.selection_autoscroll_ticker = Some(selection);
        if let Err(error) = self.pending.begin_mount() {
            self.surface_persistent_error(error);
            return;
        }
        if let Err(error) = self.bind_data(&retained) {
            self.surface_persistent_error(error);
        }
        if let Err(error) = self.bind_columns(&retained) {
            self.surface_persistent_error(error);
        }
        if let Err(error) = self.bind_selection(&retained) {
            self.surface_persistent_error(error);
        }
        self.force_body_reset = true;
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retire_all_routes();
        self.demand_motion.reset();
        let effects = self.interaction.cancel_all();
        let _ = self.apply_header_interaction_effects(effects);
        self.clear_active_pins();
        self.stop_reorder_autoscroll();
        self.reorder_autoscroll_ticker = None;
        self.stop_selection_autoscroll();
        self.selection_autoscroll_ticker = None;
        self.mount_ctx = None;
    }
}

impl<CellInput, RowKey, ColumnKey> Accessible for TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let error = self
            .presentation_error
            .as_ref()
            .filter(|error| error.kind == TableErrorKind::BudgetExceeded);
        let (row_scroll_fraction, column_scroll_fraction) = self.accessibility_scroll_fractions();
        let mut node = AccessibilityNode::new(AccessibilityRole::Table)
            .element_id(self.owner_id)
            .name(error.map_or_else(
                || "Table".to_owned(),
                |error| format!("Table unavailable: {}", error.message),
            ))
            .state(AccessibilityState {
                multiselectable: self.selection.is_some(),
                disabled: error.is_some(),
                ..AccessibilityState::default()
            })
            .payload(
                RolePayload::table(
                    self.data_snapshot.row_count().get(),
                    self.column_snapshot.column_count().get(),
                    row_scroll_fraction,
                    column_scroll_fraction,
                )
                .expect("Table scroll fractions are normalized before projection"),
            );
        if error.is_none() {
            node = node
                .action(AccessibilityAction::ScrollUp)
                .action(AccessibilityAction::ScrollDown)
                .action(AccessibilityAction::ScrollLeft)
                .action(AccessibilityAction::ScrollRight);
            if let Some(active) = self.active_accessibility_element_id() {
                node = node.active_descendant(active);
            }
        }
        Some(node)
    }

    fn is_semantic_boundary(&self) -> bool {
        self.budget_blocked()
    }

    fn accessibility_child_hidden(&self, _index: usize) -> bool {
        self.budget_blocked()
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        if self.budget_blocked() {
            return EventOutcome::ignored();
        }
        let moved = match request {
            AccessibilityActionRequest::ScrollUp => self.scroll_accessibility_page(0.0, -1.0),
            AccessibilityActionRequest::ScrollDown => self.scroll_accessibility_page(0.0, 1.0),
            AccessibilityActionRequest::ScrollLeft => self.scroll_accessibility_page(-1.0, 0.0),
            AccessibilityActionRequest::ScrollRight => self.scroll_accessibility_page(1.0, 0.0),
            AccessibilityActionRequest::SetTableScrollFraction { x, y } => {
                self.set_accessibility_scroll_fractions(*x, *y)
            }
            AccessibilityActionRequest::RevealTableCell {
                row,
                column,
                alignment,
            } => {
                let row = TableIndex::new(*row);
                let column = TableIndex::new(*column);
                if row >= self.data_snapshot.row_count()
                    || column >= self.column_snapshot.column_count()
                {
                    return EventOutcome::ignored();
                }
                self.set_active_target(row, column);
                let alignment = match alignment {
                    AccessibilityRevealAlignment::Nearest => RevealAlignment::Nearest,
                    AccessibilityRevealAlignment::Start => RevealAlignment::Start,
                    AccessibilityRevealAlignment::Center => RevealAlignment::Center,
                    AccessibilityRevealAlignment::End => RevealAlignment::End,
                };
                return match self.reveal_table_cell(CellVicinity::new(row, column), alignment) {
                    Ok(_) => EventOutcome::layout().with_layout_target(self.owner_id),
                    Err(_) => EventOutcome::ignored(),
                };
            }
            AccessibilityActionRequest::Press
            | AccessibilityActionRequest::SetValue(_)
            | AccessibilityActionRequest::ReplaceSelectedText(_)
            | AccessibilityActionRequest::SetNumericValue(_)
            | AccessibilityActionRequest::Increment
            | AccessibilityActionRequest::Decrement
            | AccessibilityActionRequest::ActivateVirtualChild(_)
            | AccessibilityActionRequest::SetScrollOffset { .. } => {
                return EventOutcome::ignored();
            }
        };
        match moved {
            Ok(true) => EventOutcome::layout().with_layout_target(self.owner_id),
            Ok(false) => EventOutcome::handled(),
            Err(_) => EventOutcome::ignored(),
        }
    }
}

impl<CellInput, RowKey, ColumnKey> ErasedTableModel
    for TypedTableModel<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn retire_routes(&mut self) {
        self.retire_all_routes();
    }

    fn position(&self) -> GridPosition {
        let local = self.scrolling_body().position();
        GridPosition {
            rows: local.rows,
            columns: self
                .scrolling_map
                .position_to_global(local.columns)
                .expect("validated retained scrolling position maps to global coordinates"),
        }
    }

    fn set_position(&mut self, position: GridPosition) -> Result<(), AxisGeometryError> {
        let count = self.column_snapshot.column_count();
        if position.columns.leading() > count
            || (position.columns.leading() == count && position.columns.intra_cell() != 0.0)
        {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        let columns = scrolling_local_position(self.scrolling_map, position.columns)?;
        self.scrolling_body_mut().set_position(GridPosition {
            rows: position.rows,
            columns,
        })?;
        let authoritative = self.scrolling_body().viewport_state();
        if let Some(frozen) = self.frozen_body_mut() {
            frozen.set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: authoritative.position.rows,
                    columns: AxisPosition::START,
                },
                local_displacement: Point::new(0.0, authoritative.local_displacement.y),
            })?;
        }
        Ok(())
    }

    fn focus_cell(&mut self, row: TableIndex, column: TableIndex) {
        self.set_active_target(row, column);
    }

    fn active_cell(&self) -> Option<(TableIndex, TableIndex)> {
        let Some(selection) = self.selection.as_ref() else {
            return self.active_cell;
        };
        let snapshot = selection.snapshot();
        let data = self.data_snapshot.revisions();
        let columns = self.column_snapshot.revisions();
        let current = crate::selection::SelectionRevisions {
            data_ordering: data.ordering,
            data_universe: data.universe,
            column_order: columns.order,
            column_schema: columns.schema,
        };
        (snapshot.cells.revisions == current)
            .then_some(snapshot.cells.active)
            .flatten()
    }

    fn focus_behavior(&self) -> FocusBehavior {
        if self.budget_blocked() {
            FocusBehavior::none()
        } else {
            FocusBehavior::focusable()
        }
    }

    fn retains_pointer_session(&self) -> bool {
        !self.interaction.is_idle()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn has_pending_resize_preview(&self) -> bool {
        self.interaction.resize_preview().is_some()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn has_active_header_interaction(&self) -> bool {
        self.interaction.has_header_interaction()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn diagnostics(&self) -> TableDiagnosticsSnapshot {
        self.current_diagnostics_snapshot()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn retained_header_capacity(&self) -> usize {
        self.scrolling_header().retained_window_capacity()
            + self
                .frozen_header()
                .map_or(0, HeaderElement::retained_window_capacity)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn published_demand_epoch(&self) -> u64 {
        self.demand_epoch
    }

    #[cfg(feature = "bench-internals")]
    fn pin_published_demand_for_bench(&self) -> Option<crate::source::TableDemandPin> {
        self.demand_lease
            .as_ref()
            .map(TableDemandLease::pin_current_for_bench)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    fn apply_row_measurements_for_test(
        &mut self,
        measurements: &[AxisMeasurement],
    ) -> Result<(), TableDataError> {
        let update = self
            .row_axis
            .snapshot()
            .applying_measurements(self.position().rows, measurements)
            .map_err(|error| {
                TableDataError::invalid(format!("invalid test Table row metric update: {error}"))
            })?;
        let _ = self.publish_row_metric_update(update)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use kui::animation::Transaction;
    use kui::component::primitives::{Empty, TextView};
    use kui::component::{EventTimestamp, InputEvent};
    use kui::environment::Environment;
    use kui::input::Modifiers;
    use kui::layout::LayoutOwner;
    use kui::state::Observable;
    use kui::{DynView, Reactive, ReactiveContext};
    use kui_test::Harness;

    use crate::source::{
        ColumnCapabilities, ColumnLayoutSnapshot, ColumnLayoutSummary, ColumnRevisions,
        ColumnWidth, IntentReceipt, ReorderRequest, ResizeRequest, SyntheticTableColumnSnapshot,
        SyntheticTableColumnSource, SyntheticTableDataSource, TableChangeListener, TableChangeSet,
        TableColumnBinding, TableColumnDescriptor, TableColumnSource, TableLoadState,
    };

    #[test]
    fn window_blur_and_external_cancel_never_commit_header_operations() {
        for reason in [
            SessionEndReason::WindowBlur,
            SessionEndReason::ExternalCancel,
            SessionEndReason::HandlerRequested,
            SessionEndReason::PointerUpClaimed,
        ] {
            assert_eq!(
                HeaderSessionEndAction::for_reason(reason),
                HeaderSessionEndAction::Cancel,
            );
        }
        assert_eq!(
            HeaderSessionEndAction::for_reason(SessionEndReason::PointerUp),
            HeaderSessionEndAction::Commit,
        );
    }

    #[test]
    fn demand_motion_resets_when_axis_metric_versions_change() {
        let rows = AxisExtents::estimated(TableIndex::new(100), 10.0).unwrap();
        let columns = AxisExtents::estimated(TableIndex::new(100), 10.0).unwrap();
        let viewport = Size::new(40.0, 40.0);
        let start = Instant::now();
        let first_rows = rows.snapshot();
        let first_columns = columns.snapshot();
        let mut tracker = TableDemandMotionTracker::default();
        let (_, sample) = tracker
            .preview_axes(
                &first_rows,
                &first_columns,
                GridPosition {
                    rows: AxisPosition::new(TableIndex::new(10), 0.0).unwrap(),
                    columns: AxisPosition::new(TableIndex::new(10), 0.0).unwrap(),
                },
                viewport,
                viewport,
                0,
                1,
                1,
                start,
            )
            .unwrap();
        tracker.commit(sample);

        let row_update = rows
            .snapshot()
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 20.0,
                }],
            )
            .unwrap();
        rows.publish(row_update.extents).unwrap();
        let after_rows = rows.snapshot();
        let after_rows_columns = columns.snapshot();
        let (motion, sample) = tracker
            .preview_axes(
                &after_rows,
                &after_rows_columns,
                GridPosition {
                    rows: AxisPosition::new(TableIndex::new(11), 0.0).unwrap(),
                    columns: AxisPosition::new(TableIndex::new(11), 0.0).unwrap(),
                },
                viewport,
                viewport,
                0,
                1,
                1,
                start + Duration::from_millis(100),
            )
            .unwrap();
        assert_eq!(motion.rows.direction, DemandDirection::Stationary);
        assert_eq!(motion.columns.direction, DemandDirection::Stationary);
        tracker.commit(sample);

        let column_update = columns
            .snapshot()
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 20.0,
                }],
            )
            .unwrap();
        columns.publish(column_update.extents).unwrap();
        let final_rows = rows.snapshot();
        let after_columns = columns.snapshot();
        let (motion, _) = tracker
            .preview_axes(
                &final_rows,
                &after_columns,
                GridPosition {
                    rows: AxisPosition::new(TableIndex::new(12), 0.0).unwrap(),
                    columns: AxisPosition::new(TableIndex::new(12), 0.0).unwrap(),
                },
                viewport,
                viewport,
                0,
                1,
                1,
                start + Duration::from_millis(200),
            )
            .unwrap();
        assert_eq!(motion.rows.direction, DemandDirection::Stationary);
        assert_eq!(motion.columns.direction, DemandDirection::Stationary);
    }

    #[derive(Clone)]
    struct LayoutProbeColumnSource {
        inner: SyntheticTableColumnSource<String, u64>,
        calls: Arc<AtomicUsize>,
        snapshot_calls: Arc<AtomicUsize>,
        failure: Arc<Mutex<Option<TableDataError>>>,
        malformed_segments: Arc<AtomicBool>,
        late_segment_calls: Arc<AtomicUsize>,
        late_segment_fail_at: Arc<AtomicUsize>,
    }

    struct LayoutProbeSnapshot {
        inner: Arc<dyn TableColumnSnapshot<String, u64>>,
        calls: Arc<AtomicUsize>,
        failure: Arc<Mutex<Option<TableDataError>>>,
        malformed_segments: Arc<AtomicBool>,
        late_segment_calls: Arc<AtomicUsize>,
        late_segment_fail_at: Arc<AtomicUsize>,
    }

    #[derive(Clone)]
    struct FailOnceColumnBindingSource {
        inner: SyntheticTableColumnSource<String, u64>,
        fail_next_binding: Arc<AtomicBool>,
    }

    #[derive(Clone)]
    struct FailOnceDataBindingSource {
        inner: SyntheticTableDataSource<String, u64, u64>,
        fail_next_binding: Arc<AtomicBool>,
    }

    impl crate::TableDataSource<String, u64, u64> for FailOnceDataBindingSource {
        fn snapshot(&self) -> Arc<dyn TableDataSnapshot<String, u64, u64>> {
            self.inner.snapshot()
        }

        fn subscribe_and_snapshot(
            &self,
            listener: TableChangeListener<TableChangeSet<u64>>,
        ) -> Result<crate::TableDataBinding<String, u64, u64>, TableDataError> {
            if self.fail_next_binding.swap(false, Ordering::AcqRel) {
                return Err(TableDataError::invalid("injected data binding failure"));
            }
            self.inner.subscribe_and_snapshot(listener)
        }

        fn open_demand(&self) -> TableDemandLease<u64> {
            self.inner.open_demand()
        }

        fn request_sort(&self, request: crate::SortRequest<u64>) -> IntentReceipt {
            self.inner.request_sort(request)
        }

        fn refresh(&self, token: crate::IntentToken) -> IntentReceipt {
            self.inner.refresh(token)
        }

        fn retry(&self, request: TableRetryRequest<u64>) -> IntentReceipt {
            self.inner.retry(request)
        }
    }

    /// Rejects every sort with `error`; everything else is the synthetic source.
    struct SortRejectingDataSource {
        inner: SyntheticTableDataSource<String, u64, u64>,
        error: TableDataError,
    }

    impl crate::TableDataSource<String, u64, u64> for SortRejectingDataSource {
        fn snapshot(&self) -> Arc<dyn TableDataSnapshot<String, u64, u64>> {
            self.inner.snapshot()
        }

        fn subscribe_and_snapshot(
            &self,
            listener: TableChangeListener<TableChangeSet<u64>>,
        ) -> Result<crate::TableDataBinding<String, u64, u64>, TableDataError> {
            self.inner.subscribe_and_snapshot(listener)
        }

        fn open_demand(&self) -> TableDemandLease<u64> {
            self.inner.open_demand()
        }

        fn request_sort(&self, request: crate::SortRequest<u64>) -> IntentReceipt {
            IntentReceipt::Rejected {
                token: request.token,
                error: self.error.clone(),
            }
        }

        fn refresh(&self, token: crate::IntentToken) -> IntentReceipt {
            self.inner.refresh(token)
        }

        fn retry(&self, request: TableRetryRequest<u64>) -> IntentReceipt {
            self.inner.retry(request)
        }
    }

    impl TableColumnSource<String, u64> for FailOnceColumnBindingSource {
        fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<String, u64>> {
            self.inner.snapshot()
        }

        fn subscribe_and_snapshot(
            &self,
            listener: TableChangeListener<TableChangeSet<u64>>,
        ) -> Result<TableColumnBinding<String, u64>, TableDataError> {
            if self.fail_next_binding.swap(false, Ordering::AcqRel) {
                return Err(TableDataError::invalid("injected column binding failure"));
            }
            self.inner.subscribe_and_snapshot(listener)
        }

        fn request_resize(&self, request: ResizeRequest<u64>) -> IntentReceipt {
            self.inner.request_resize(request)
        }

        fn request_reorder(&self, request: ReorderRequest<u64>) -> IntentReceipt {
            self.inner.request_reorder(request)
        }

        fn try_submit_measurements(
            &self,
            measurements: ColumnMeasurementBatch<u64>,
        ) -> Result<(), TableDataError> {
            self.inner.try_submit_measurements(measurements)
        }
    }

    struct InstrumentedColumnSnapshot {
        inner: Arc<SyntheticTableColumnSnapshot<String, u64>>,
        descriptor_reads: Arc<AtomicUsize>,
        inverse_enabled: bool,
    }

    impl TableColumnSnapshot<String, u64> for InstrumentedColumnSnapshot {
        fn revisions(&self) -> ColumnRevisions {
            self.inner.revisions()
        }

        fn column_count(&self) -> TableIndex {
            self.inner.column_count()
        }

        fn column_key(&self, column: TableIndex) -> TableLoadState<u64> {
            self.inner.column_key(column)
        }

        fn descriptor(
            &self,
            column: TableIndex,
        ) -> TableLoadState<Arc<TableColumnDescriptor<String, u64>>> {
            self.descriptor_reads.fetch_add(1, Ordering::Relaxed);
            self.inner.descriptor(column)
        }

        fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
            self.inner.metrics()
        }

        fn layout_summary(&self) -> ColumnLayoutSummary {
            self.inner.layout_summary()
        }

        fn layout_for(
            &self,
            constraint_width: f64,
        ) -> Result<ColumnLayoutSnapshot, TableDataError> {
            self.inner.layout_for(constraint_width)
        }

        fn layout_for_resize_preview(
            &self,
            constraint_width: f64,
            column: &u64,
            observed_index: TableIndex,
            width: f64,
        ) -> Result<ColumnLayoutSnapshot, TableDataError> {
            self.inner
                .layout_for_resize_preview(constraint_width, column, observed_index, width)
        }

        fn display_index_of(&self, key: &u64) -> Option<TableIndex> {
            (self.inverse_enabled && *key < self.inner.column_count().get())
                .then(|| TableIndex::new(*key))
        }
    }

    #[derive(Debug)]
    struct FrozenRejectingProvider {
        count: TableIndex,
    }

    #[derive(Debug)]
    struct LateSegmentProvider {
        count: TableIndex,
        calls: Arc<AtomicUsize>,
        fail_at: Arc<AtomicUsize>,
    }

    impl kui::composites::AxisExtentProvider for LateSegmentProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            // The scrolling segment for the fixture is global [2, 8). Point
            // and local-window queries remain valid; only a later full-segment
            // validation is adversarially fallible.
            if range.start() == TableIndex::new(2) && range.end_exclusive() == self.count {
                let call = self.calls.fetch_add(1, Ordering::Relaxed);
                if call == self.fail_at.load(Ordering::Relaxed) {
                    return Err(AxisGeometryError::CountMismatch);
                }
            }
            Ok(range.len() as f64 * 80.0)
        }
    }

    impl kui::composites::AxisExtentProvider for FrozenRejectingProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            if range.start() == TableIndex::ZERO && range.len() > 1 {
                Err(AxisGeometryError::CountMismatch)
            } else {
                Ok(range.len() as f64 * 80.0)
            }
        }
    }

    impl TableColumnSnapshot<String, u64> for LayoutProbeSnapshot {
        fn revisions(&self) -> ColumnRevisions {
            self.inner.revisions()
        }

        fn column_count(&self) -> TableIndex {
            self.inner.column_count()
        }

        fn column_key(&self, column: TableIndex) -> TableLoadState<u64> {
            self.inner.column_key(column)
        }

        fn descriptor(
            &self,
            column: TableIndex,
        ) -> TableLoadState<Arc<TableColumnDescriptor<String, u64>>> {
            self.inner.descriptor(column)
        }

        fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
            self.inner.metrics()
        }

        fn layout_summary(&self) -> ColumnLayoutSummary {
            self.inner.layout_summary()
        }

        fn layout_for(
            &self,
            constraint_width: f64,
        ) -> Result<ColumnLayoutSnapshot, TableDataError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some(error) = self
                .failure
                .lock()
                .expect("failure probe poisoned")
                .as_ref()
            {
                Err(error.clone())
            } else if self.malformed_segments.load(Ordering::Relaxed) {
                let metrics = AxisExtents::provider_backed(Arc::new(FrozenRejectingProvider {
                    count: self.inner.column_count(),
                }))
                .expect("synthetic malformed provider has a valid declared count")
                .snapshot();
                Ok(ColumnLayoutSnapshot {
                    revisions: self.inner.revisions(),
                    constraint_width,
                    total_estimate: self.inner.column_count().get() as f64 * 80.0,
                    metrics,
                })
            } else if self.late_segment_fail_at.load(Ordering::Relaxed) != usize::MAX {
                let metrics = AxisExtents::provider_backed(Arc::new(LateSegmentProvider {
                    count: self.inner.column_count(),
                    calls: Arc::clone(&self.late_segment_calls),
                    fail_at: Arc::clone(&self.late_segment_fail_at),
                }))
                .expect("late-failing provider has a valid declared count")
                .snapshot();
                Ok(ColumnLayoutSnapshot {
                    revisions: self.inner.revisions(),
                    constraint_width,
                    total_estimate: self.inner.column_count().get() as f64 * 80.0,
                    metrics,
                })
            } else {
                self.inner.layout_for(constraint_width)
            }
        }

        fn layout_for_resize_preview(
            &self,
            constraint_width: f64,
            column: &u64,
            observed_index: TableIndex,
            width: f64,
        ) -> Result<ColumnLayoutSnapshot, TableDataError> {
            self.inner
                .layout_for_resize_preview(constraint_width, column, observed_index, width)
        }

        fn display_index_of(&self, key: &u64) -> Option<TableIndex> {
            self.inner.display_index_of(key)
        }
    }

    impl TableColumnSource<String, u64> for LayoutProbeColumnSource {
        fn snapshot(&self) -> Arc<dyn TableColumnSnapshot<String, u64>> {
            self.snapshot_calls.fetch_add(1, Ordering::Relaxed);
            Arc::new(LayoutProbeSnapshot {
                inner: self.inner.snapshot(),
                calls: Arc::clone(&self.calls),
                failure: Arc::clone(&self.failure),
                malformed_segments: Arc::clone(&self.malformed_segments),
                late_segment_calls: Arc::clone(&self.late_segment_calls),
                late_segment_fail_at: Arc::clone(&self.late_segment_fail_at),
            })
        }

        fn subscribe_and_snapshot(
            &self,
            listener: TableChangeListener<TableChangeSet<u64>>,
        ) -> Result<TableColumnBinding<String, u64>, TableDataError> {
            let binding = TableColumnSource::subscribe_and_snapshot(&self.inner, listener)?;
            self.snapshot_calls.fetch_add(1, Ordering::Relaxed);
            Ok(crate::TableSourceBinding::new(
                Arc::new(LayoutProbeSnapshot {
                    inner: binding.snapshot,
                    calls: Arc::clone(&self.calls),
                    failure: Arc::clone(&self.failure),
                    malformed_segments: Arc::clone(&self.malformed_segments),
                    late_segment_calls: Arc::clone(&self.late_segment_calls),
                    late_segment_fail_at: Arc::clone(&self.late_segment_fail_at),
                }),
                binding.subscription,
            ))
        }

        fn request_resize(&self, request: ResizeRequest<u64>) -> IntentReceipt {
            self.inner.request_resize(request)
        }

        fn request_reorder(&self, request: ReorderRequest<u64>) -> IntentReceipt {
            self.inner.request_reorder(request)
        }

        fn try_submit_measurements(
            &self,
            measurements: ColumnMeasurementBatch<u64>,
        ) -> Result<(), TableDataError> {
            self.inner.try_submit_measurements(measurements)
        }
    }

    type ProbeTable = (
        Table<String, u64, u64>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        Arc<Mutex<Option<TableDataError>>>,
        Arc<AtomicBool>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    );

    fn probe_table(failure: Option<TableDataError>) -> ProbeTable {
        let data = Arc::new(
            SyntheticTableDataSource::new(
                TableIndex::new(100),
                String::from("cell"),
                TableIndex::get,
            )
            .retain_demand_for_test(),
        );
        let width = ColumnWidth::fixed(80.0).unwrap();
        let columns = SyntheticTableColumnSource::new(TableIndex::new(8), width, move |index| {
            TableColumnDescriptor::<String, u64>::custom(
                index.get(),
                format!("column {}", index.get()),
                width,
                ColumnCapabilities::default(),
                Arc::new(move |_| {
                    Box::new(TextView::new(format!("column {}", index.get()))) as Box<dyn AnyView>
                }),
                Arc::new(|context| {
                    Box::new(TextView::new(context.input.clone())) as Box<dyn AnyView>
                }),
                Arc::new(|input| Arc::from(input.as_str())),
            )
        })
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let snapshot_calls = Arc::new(AtomicUsize::new(0));
        let failure = Arc::new(Mutex::new(failure));
        let malformed_segments = Arc::new(AtomicBool::new(false));
        let late_segment_calls = Arc::new(AtomicUsize::new(0));
        let late_segment_fail_at = Arc::new(AtomicUsize::new(usize::MAX));
        let columns = Arc::new(LayoutProbeColumnSource {
            inner: columns,
            calls: Arc::clone(&calls),
            snapshot_calls: Arc::clone(&snapshot_calls),
            failure: Arc::clone(&failure),
            malformed_segments: Arc::clone(&malformed_segments),
            late_segment_calls: Arc::clone(&late_segment_calls),
            late_segment_fail_at: Arc::clone(&late_segment_fail_at),
        });
        (
            Table::new(data, columns),
            calls,
            snapshot_calls,
            failure,
            malformed_segments,
            late_segment_calls,
            late_segment_fail_at,
        )
    }

    fn typed_probe_model(harness: &mut Harness) -> &mut TypedTableModel<String, u64, u64> {
        fn find_table(node: &mut dyn kui::component::AnyElement) -> Option<&mut TableElement> {
            if node.as_any().is::<TableElement>() {
                return node.as_any_mut().downcast_mut::<TableElement>();
            }
            for child in node.children_mut() {
                if let Some(table) = find_table(child.as_mut()) {
                    return Some(table);
                }
            }
            None
        }

        let root = harness
            .container_mut()
            .reconciler_mut()
            .root_mut()
            .expect("probe Table root");
        let table = find_table(root).expect("probe tree contains one TableElement");
        table
            .model
            .as_any_mut()
            .downcast_mut::<TypedTableModel<String, u64, u64>>()
            .expect("probe model keeps its concrete source types")
    }

    #[test]
    fn failed_bindings_rollback_routes_and_remount_recaptures_all_inputs() {
        let data: Arc<dyn crate::TableDataSource<String, u64, u64>> =
            Arc::new(FailOnceDataBindingSource {
                inner: SyntheticTableDataSource::<String, u64, u64>::new(
                    TableIndex::new(100),
                    String::from("cell"),
                    TableIndex::get,
                ),
                fail_next_binding: Arc::new(AtomicBool::new(true)),
            });
        let width = ColumnWidth::fixed(80.0).unwrap();
        let columns: Arc<dyn TableColumnSource<String, u64>> =
            Arc::new(FailOnceColumnBindingSource {
                inner: SyntheticTableColumnSource::new(TableIndex::new(8), width, move |index| {
                    TableColumnDescriptor::text(
                        index.get(),
                        format!("column {}", index.get()),
                        width,
                        ColumnCapabilities::default(),
                    )
                })
                .unwrap(),
                fail_next_binding: Arc::new(AtomicBool::new(true)),
            });
        let selection = Arc::new(crate::TableSelectionController::<u64>::new());
        selection.set_listener_sequence_for_test(u64::MAX);
        let show = Observable::new(true);
        let observed_show = show.clone();
        let retained_data = Arc::clone(&data);
        let retained_columns = Arc::clone(&columns);
        let retained_selection = Arc::clone(&selection);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    DynView::new({
                        if ctx.read(&observed_show) {
                            Box::new(
                                Table::new(
                                    Arc::clone(&retained_data),
                                    Arc::clone(&retained_columns),
                                )
                                .selection_controller(Arc::clone(&retained_selection)),
                            ) as Box<dyn AnyView>
                        } else {
                            Box::new(Empty) as Box<dyn AnyView>
                        }
                    })
                }))
            });

        harness.pump();
        {
            let model = typed_probe_model(&mut harness);
            assert_eq!(model.pending.active_data_epoch(), 0);
            assert_eq!(model.pending.active_column_epoch(), 0);
            assert_eq!(model.pending.active_selection_epoch(), 0);
            assert!(model.data_subscription.is_none());
            assert!(model.column_subscription.is_none());
            assert!(model.selection_subscription.is_none());
            assert!(model.demand_lease.is_none());
        }

        show.set(false);
        harness.pump();
        selection.set_listener_sequence_for_test(1);
        show.set(true);
        harness.pump();

        let model = typed_probe_model(&mut harness);
        assert!(model.pending.active_data_epoch() > 0);
        assert!(model.pending.active_column_epoch() > 0);
        assert!(model.pending.active_selection_epoch() > 0);
        assert!(model.data_subscription.is_some());
        assert!(model.column_subscription.is_some());
        assert!(model.selection_subscription.is_some());
    }

    #[test]
    fn table_mount_cannot_miss_selection_commit_stored_during_binding() {
        let (table, ..) = probe_table(None);
        let selection = Arc::new(crate::TableSelectionController::<u64>::new());
        let writer = Arc::new(Mutex::new(None));
        let writer_slot = Arc::clone(&writer);
        let hook_selection = Arc::clone(&selection);
        selection.set_after_binding_snapshot_hook_for_test(Arc::new(move || {
            let writer_selection = Arc::clone(&hook_selection);
            let handle = std::thread::spawn(move || {
                writer_selection.set_active(
                    crate::SelectionRevisions::default(),
                    TableIndex::ZERO,
                    TableIndex::ZERO,
                );
            });
            *writer_slot.lock().expect("writer slot poisoned") = Some(handle);
            while hook_selection.snapshot().cells.active
                != Some((TableIndex::ZERO, TableIndex::ZERO))
            {
                std::thread::yield_now();
            }
        }));

        let data = Arc::clone(&table.data);
        let columns = Arc::clone(&table.columns);
        let retained_selection = Arc::clone(&selection);
        let factory_runs = Arc::new(AtomicUsize::new(0));
        let observed_factory_runs = Arc::clone(&factory_runs);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                observed_factory_runs.fetch_add(1, Ordering::Relaxed);
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .selection_controller(Arc::clone(&retained_selection)),
                ) as Box<dyn AnyView>
            });

        harness.pump();
        writer
            .lock()
            .expect("writer slot poisoned")
            .take()
            .expect("snapshot hook starts one writer")
            .join()
            .expect("selection writer completes");
        harness.pump();

        assert_eq!(
            typed_probe_model(&mut harness).active_cell,
            Some((TableIndex::ZERO, TableIndex::ZERO)),
        );
        assert_eq!(factory_runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unchanged_demand_policy_reuses_the_existing_wide_projection() {
        let (table, ..) = probe_table(None);
        let data = Arc::clone(&table.data);
        let columns = Arc::clone(&table.columns);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(Table::new(Arc::clone(&data), Arc::clone(&columns))) as Box<dyn AnyView>
            });
        harness.pump_until_idle();

        let (first, owner_id) = {
            let model = typed_probe_model(&mut harness);
            (
                model
                    .demand_lease
                    .as_ref()
                    .and_then(TableDemandLease::latest_for_test)
                    .expect("initial layout publishes demand"),
                model.owner_id,
            )
        };
        {
            let registry = harness.container_mut().dirty_registry();
            registry.record_layout_changed(owner_id);
            registry.mark_dirty_with_kind(owner_id, kui::component::DirtyKind::Paint);
        }
        harness.pump();

        let second = typed_probe_model(&mut harness)
            .demand_lease
            .as_ref()
            .and_then(TableDemandLease::latest_for_test)
            .expect("unchanged follow-up layout publishes demand");
        assert!(second.epoch() > first.epoch());
        assert!(
            first.same_policy_identity(&second),
            "epoch-only publication must retain the immutable policy identity",
        );
        assert!(std::ptr::eq(first.column_keys(), second.column_keys()));
    }

    #[test]
    fn metrics_only_column_revision_does_not_replace_demand_policy_identity() {
        fn window(priority: DemandPriority) -> TableDemandWindow {
            TableDemandWindow::new(
                priority,
                smallvec::smallvec![CellRange::new(
                    AxisRange::from_u64(10, 20).unwrap(),
                    AxisRange::from_u64(30, 40).unwrap(),
                )],
            )
            .unwrap()
        }

        let key = |_metrics| DemandPolicyKey {
            data_source_epoch: 7,
            column_source_epoch: 11,
            data_generation: 13,
            column_content_revision: 17,
            column_order_revision: 19,
            column_schema_revision: 23,
            visible: window(DemandPriority::Visible),
            overscan: window(DemandPriority::Overscan),
            predicted: window(DemandPriority::Predicted),
            row_direction: DemandDirection::Stationary,
            column_direction: DemandDirection::Stationary,
            row_velocity_bits: 0.0_f64.to_bits(),
            column_velocity_bits: 0.0_f64.to_bits(),
        };

        assert_eq!(key(29), key(31));
    }

    fn probe_scrollbar_tracks(harness: &mut Harness) -> (Rect, Rect) {
        let ids = {
            let model = typed_probe_model(harness);
            model
                .scrolling_body()
                .children()
                .iter()
                .map(|child| child.as_ref().element_id())
                .collect::<Vec<_>>()
        };
        let bounds = ids
            .into_iter()
            .filter_map(|id| harness.bounds_of(id))
            .collect::<Vec<_>>();
        let vertical = bounds
            .iter()
            .copied()
            .find(|bounds| bounds.width() <= 20.0 && bounds.height() > bounds.width() * 2.0)
            .expect("vertical Table scrollbar track");
        let horizontal = bounds
            .iter()
            .copied()
            .find(|bounds| bounds.height() <= 20.0 && bounds.width() > bounds.height() * 2.0)
            .expect("horizontal Table scrollbar track");
        (vertical, horizontal)
    }

    fn dispatch_thumb_drag(
        harness: &mut Harness,
        track: Rect,
        horizontal: bool,
        content_extent: f32,
        scroll_offset: f32,
        drag: f32,
    ) -> (f32, f32) {
        let track_extent = if horizontal {
            track.width()
        } else {
            track.height()
        };
        let scroll_range = (content_extent - track_extent).max(0.0);
        let thumb_extent = (track_extent * track_extent / content_extent).max(24.0);
        let thumb_leading = if scroll_range == 0.0 {
            0.0
        } else {
            (scroll_offset / scroll_range) * (track_extent - thumb_extent)
        };
        let (x, y, next_x, next_y) = if horizontal {
            let x = track.left() + thumb_leading + thumb_extent * 0.5;
            let y = track.bottom() - 2.0;
            (x, y, x + drag, y)
        } else {
            let x = track.right() - 2.0;
            let y = track.top() + thumb_leading + thumb_extent * 0.5;
            (x, y, x, y + drag)
        };
        let press = harness.dispatch(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp: EventTimestamp::now(),
        });
        assert!(
            press.is_handled(),
            "{} thumb press at ({x}, {y}) in {track:?} must start a drag session",
            if horizontal { "horizontal" } else { "vertical" },
        );
        harness.dispatch_settle_once(InputEvent::MouseMoved {
            x: next_x,
            y: next_y,
            timestamp: EventTimestamp::now(),
        });
        (next_x, next_y)
    }

    #[test]
    fn pending_scrollbar_offsets_drive_frozen_header_and_demand_in_the_same_frame() {
        let (table, _calls, _snapshot_calls, _failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(None);
        let data = Arc::clone(&table.data);
        let columns = Arc::clone(&table.columns);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .frozen_columns(TableIndex::new(2))
                        .physics(ScrollPhysics::disabled())
                        .scrollbar_visibility(ScrollbarVisibility::Always),
                ) as Box<dyn AnyView>
            });
        harness.pump_until_idle();
        let owner_id = {
            let model = typed_probe_model(&mut harness);
            model
                .set_position(GridPosition {
                    rows: AxisPosition::new(TableIndex::new(10), 0.0).unwrap(),
                    columns: AxisPosition::new(TableIndex::new(4), 0.0).unwrap(),
                })
                .unwrap();
            model.owner_id
        };
        {
            let registry = harness.container_mut().dirty_registry();
            registry.record_layout_changed(owner_id);
            registry.mark_dirty_with_kind(owner_id, kui::component::DirtyKind::Paint);
        }
        harness.pump();

        let (vertical, horizontal) = probe_scrollbar_tracks(&mut harness);
        let vertical_end = dispatch_thumb_drag(
            &mut harness,
            vertical,
            false,
            100.0 * 28.0,
            10.0 * 28.0,
            40.0,
        );
        let model = typed_probe_model(&mut harness);
        let authoritative_after_vertical = model.scrolling_body().position();
        assert_eq!(
            model.frozen_body().unwrap().position().rows,
            authoritative_after_vertical.rows,
            "the frozen body must mirror a pending thumb update in the same layout frame",
        );
        assert!(
            model
                .frame_projection
                .as_ref()
                .unwrap()
                .regions
                .iter()
                .all(|region| region
                    .rows
                    .contains(authoritative_after_vertical.rows.leading())),
            "the frame projection/demand authority must use the post-thumb row position",
        );
        harness.mouse_up(MouseButton::Left, vertical_end.0, vertical_end.1);

        let _horizontal_end =
            dispatch_thumb_drag(&mut harness, horizontal, true, 6.0 * 80.0, 2.0 * 80.0, 35.0);
        let authoritative = typed_probe_model(&mut harness).scrolling_body().position();
        let leading_global = TableIndex::new(
            authoritative
                .columns
                .leading()
                .get()
                .checked_add(2)
                .unwrap(),
        );
        let header_label = format!("column {}", leading_global.get());
        let header = harness
            .query()
            .with_role(AccessibilityRole::ColumnHeader)
            .with_label(&header_label)
            .one();
        let header_x = header
            .bounds
            .expect("leading scrolling header bounds")
            .origin
            .x;
        let expected_x = 160.0 - authoritative.columns.intra_cell() as f32;
        assert!(
            (header_x - expected_x).abs() < 1.0,
            "the header must use the post-thumb column position in the same frame: header={header_x}, expected={expected_x}, position={authoritative:?}",
        );
        let model = typed_probe_model(&mut harness);
        assert!(
            model
                .frame_projection
                .as_ref()
                .unwrap()
                .regions
                .iter()
                .any(|region| region.columns.contains(leading_global)),
            "the frame projection/demand authority must use the post-thumb column position",
        );
    }

    #[test]
    fn frozen_and_scrolling_row_measurements_publish_once_and_adopt_one_snapshot_and_anchor() {
        let (table, _calls, _snapshot_calls, _failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(None);
        let data = Arc::clone(&table.data);
        let columns = Arc::clone(&table.columns);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .frozen_columns(TableIndex::new(2))
                        .row_height(crate::RowHeight::estimated(30.0).unwrap()),
                ) as Box<dyn AnyView>
            });
        harness.pump_until_idle();
        let (before_publications, before_version, owner_id) = {
            let model = typed_probe_model(&mut harness);
            (
                model.diagnostics.row_metric_publications,
                model.row_axis.snapshot().version(),
                model.owner_id,
            )
        };
        let requested = AxisPosition::new(TableIndex::new(50), 7.0).unwrap();
        harness.advance_time(Duration::from_millis(100));
        typed_probe_model(&mut harness)
            .set_position(GridPosition {
                rows: requested,
                columns: AxisPosition::new(TableIndex::new(2), 0.0).unwrap(),
            })
            .unwrap();
        {
            let registry = harness.container_mut().dirty_registry();
            registry.record_layout_changed(owner_id);
            registry.mark_dirty_with_kind(owner_id, kui::component::DirtyKind::Paint);
        }

        harness.pump();

        let model = typed_probe_model(&mut harness);
        let authoritative = model.row_axis.snapshot();
        let scrolling = model.scrolling_body().row_metrics_snapshot();
        let frozen = model
            .frozen_body()
            .expect("fixture retains a frozen body")
            .row_metrics_snapshot();
        assert_eq!(
            model.diagnostics.row_metric_publications,
            before_publications + 1,
        );
        assert_eq!(authoritative.version(), before_version + 1);
        assert!(scrolling.same_state(&authoritative));
        assert!(frozen.same_state(&authoritative));
        assert_eq!(model.scrolling_body().position().rows, requested);
        assert_eq!(model.frozen_body().unwrap().position().rows, requested);
        let demand = model
            .demand_lease
            .as_ref()
            .and_then(TableDemandLease::latest_for_test)
            .expect("the measured frame must publish final demand");
        assert_eq!(demand.row_direction(), DemandDirection::Stationary);
        assert_eq!(demand.row_velocity(), 0.0);
        assert_eq!(
            demand.predicted().regions(),
            demand.overscan().regions(),
            "a same-frame row metric version change must discard pre-measure speculation",
        );
    }

    #[test]
    fn layout_failure_is_called_once_and_surfaces_without_metrics_fallback() {
        let expected = TableDataError::invalid("injected layout_for failure");
        let (table, calls, snapshot_calls, _failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(Some(expected.clone()));
        let env = Environment::new();
        let mut build = BuildContext::new(&env);
        let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
        let snapshot_calls_before_layout = snapshot_calls.load(Ordering::Relaxed);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(
            &mut model,
            BoxConstraints::tight(Size::new(400.0, 240.0)),
            &mut layout,
        );

        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            snapshot_calls.load(Ordering::Relaxed) - snapshot_calls_before_layout,
            1,
        );
        assert_eq!(model.presentation_error, Some(expected));
    }

    #[test]
    fn rejected_sort_intent_surfaces_the_source_error() {
        let (table, _calls, _snapshot_calls, _failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(None);
        let env = Environment::new();
        let mut build = BuildContext::new(&env);
        let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
        let token = crate::source::IntentToken::new(7).unwrap();
        let invalidation = model.dispatch_sort_request(crate::source::SortRequest::single(
            0,
            crate::source::SortDirection::Ascending,
            token,
        ));
        assert_eq!(
            invalidation,
            EventInvalidation::LAYOUT.union(EventInvalidation::PAINT)
        );
        assert_eq!(
            model.presentation_error,
            Some(TableDataError::invalid("synthetic source is immutable"))
        );
    }

    #[test]
    fn sort_rejection_other_than_invalid_source_leaves_no_error_on_screen() {
        for kind in [
            TableErrorKind::Retryable,
            TableErrorKind::Permanent,
            TableErrorKind::StaleIntent,
            TableErrorKind::BudgetExceeded,
            TableErrorKind::WouldBlock,
        ] {
            let (mut table, _calls, _snapshot_calls, _failure, _malformed, _late, _late_fail_at) =
                probe_table(None);
            table.data = Arc::new(SortRejectingDataSource {
                inner: SyntheticTableDataSource::new(
                    TableIndex::new(100),
                    String::from("cell"),
                    TableIndex::get,
                ),
                error: TableDataError::new(kind.clone(), "sort rejected"),
            });
            let env = Environment::new();
            let mut build = BuildContext::new(&env);
            let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
            let invalidation = model.dispatch_sort_request(crate::source::SortRequest::single(
                0,
                crate::source::SortDirection::Ascending,
                crate::source::IntentToken::new(7).unwrap(),
            ));
            assert_eq!(invalidation, EventInvalidation::NONE, "{kind:?}");
            assert_eq!(model.presentation_error, None, "{kind:?}");
        }
    }

    #[test]
    fn retained_data_invalidation_clips_both_axes_and_ignores_disjoint_changes() {
        let columns = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(20),
            ColumnWidth::fixed(80.0).unwrap(),
            |index| {
                TableColumnDescriptor::text(
                    index.get(),
                    format!("Column {}", index.get()),
                    ColumnWidth::fixed(80.0).unwrap(),
                    ColumnCapabilities::default(),
                )
            },
        )
        .unwrap();
        let snapshot = InstrumentedColumnSnapshot {
            inner: columns.snapshot(),
            descriptor_reads: Arc::new(AtomicUsize::new(0)),
            inverse_enabled: true,
        };
        let retained = [CellRange::new(
            AxisRange::from_u64(5, 8).unwrap(),
            AxisRange::from_u64(2, 5).unwrap(),
        )];
        let revisions = crate::source::DataRevisions::default();

        let overlapping = translate_data_change(
            &DataChangeSet {
                sequence: 1,
                revisions,
                kind: DataChangeKind::Rows(smallvec::smallvec![AxisRange::from_u64(0, 7).unwrap()]),
            },
            &snapshot,
            &retained,
        );
        assert_eq!(
            overlapping.ranges(),
            &[CellRange::new(
                AxisRange::from_u64(5, 7).unwrap(),
                AxisRange::from_u64(2, 5).unwrap(),
            )]
        );

        let disjoint_rows = translate_data_change(
            &DataChangeSet {
                sequence: 2,
                revisions,
                kind: DataChangeKind::Rows(smallvec::smallvec![
                    AxisRange::from_u64(10, 12).unwrap()
                ]),
            },
            &snapshot,
            &retained,
        );
        assert!(!disjoint_rows.is_reset());
        assert!(disjoint_rows.ranges().is_empty());

        let disjoint_column = translate_data_change(
            &DataChangeSet {
                sequence: 3,
                revisions,
                kind: DataChangeKind::Cells {
                    rows: smallvec::smallvec![AxisRange::from_u64(5, 6).unwrap()],
                    columns: ChangedColumns::Keys(smallvec::smallvec![9]),
                },
            },
            &snapshot,
            &retained,
        );
        assert!(!disjoint_column.is_reset());
        assert!(disjoint_column.ranges().is_empty());
    }

    #[test]
    fn missing_inverse_lookup_resets_only_retained_window_without_descriptor_scans() {
        let columns = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(20),
            ColumnWidth::fixed(80.0).unwrap(),
            |index| {
                TableColumnDescriptor::text(
                    index.get(),
                    format!("Column {}", index.get()),
                    ColumnWidth::fixed(80.0).unwrap(),
                    ColumnCapabilities::default(),
                )
            },
        )
        .unwrap();
        let descriptor_reads = Arc::new(AtomicUsize::new(0));
        let snapshot = InstrumentedColumnSnapshot {
            inner: columns.snapshot(),
            descriptor_reads: Arc::clone(&descriptor_reads),
            inverse_enabled: false,
        };
        let retained = [CellRange::new(
            AxisRange::from_u64(5, 8).unwrap(),
            AxisRange::from_u64(2, 5).unwrap(),
        )];
        let translated = translate_data_change(
            &DataChangeSet {
                sequence: 1,
                revisions: crate::source::DataRevisions::default(),
                kind: DataChangeKind::Cells {
                    rows: smallvec::smallvec![AxisRange::from_u64(5, 6).unwrap()],
                    columns: ChangedColumns::Keys(smallvec::smallvec![9]),
                },
            },
            &snapshot,
            &retained,
        );

        assert!(translated.is_reset());
        assert_eq!(descriptor_reads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn cells_change_invalidates_row_keys_for_affected_rows() {
        let (table, ..) = probe_table(None);
        let env = Environment::new();
        let mut build = BuildContext::new(&env);
        let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
        model
            .projected_rows
            .insert(TableIndex::new(3), ProjectedValue::Ready(1_003));
        model
            .projected_rows
            .insert(TableIndex::new(8), ProjectedValue::Ready(1_008));

        model.invalidate_row_projection(&DataChangeKind::Cells {
            rows: smallvec::smallvec![AxisRange::from_u64(2, 5).unwrap()],
            columns: ChangedColumns::Keys(smallvec::smallvec![10]),
        });

        assert!(!model.projected_rows.contains_key(&TableIndex::new(3)));
        assert!(model.projected_rows.contains_key(&TableIndex::new(8)));
    }

    #[test]
    fn same_revision_layout_failure_recovers_after_a_successful_geometry_transaction() {
        let (table, calls, _snapshot_calls, failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(Some(TableDataError::invalid("transient layout failure")));
        let env = Environment::new();
        let mut build = BuildContext::new(&env);
        let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(400.0, 240.0));

        Element::layout(&mut model, constraints, &mut layout);
        assert!(model.presentation_error.is_some());
        *failure.lock().expect("failure probe poisoned") = None;
        Element::layout(&mut model, constraints, &mut layout);

        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(model.presentation_error.is_none());
    }

    #[test]
    fn malformed_frozen_segment_preserves_the_last_valid_pair_position_and_demand() {
        let (table, _calls, _snapshot_calls, _failure, malformed, _late_calls, _late_fail_at) =
            probe_table(None);
        let table = table.frozen_columns(TableIndex::new(2));
        let env = Environment::new();
        let mut build = BuildContext::new(&env);
        let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(400.0, 240.0));
        Element::layout(&mut model, constraints, &mut layout);
        ErasedTableModel::set_position(
            &mut model,
            GridPosition {
                rows: AxisPosition::new(TableIndex::new(5), 0.0).unwrap(),
                columns: AxisPosition::new(TableIndex::new(4), 0.0).unwrap(),
            },
        )
        .unwrap();
        Element::layout(&mut model, constraints, &mut layout);

        let scrolling_axis = model.applied_scrolling_axis.clone();
        let frozen_axis = model.applied_frozen_axis.clone().unwrap();
        let scrolling_position = model.scrolling_body().position();
        let frozen_position = model.frozen_body().unwrap().position();
        let scrolling_map = model.scrolling_map;
        let frozen_map = model.frozen_map;
        let demand_epoch = model.demand_epoch;
        let frame = Arc::clone(model.frame_projection.as_ref().unwrap());

        malformed.store(true, Ordering::Relaxed);
        Element::layout(&mut model, constraints, &mut layout);

        assert!(model.applied_scrolling_axis.same_state(&scrolling_axis));
        assert!(
            model
                .applied_frozen_axis
                .as_ref()
                .unwrap()
                .same_state(&frozen_axis)
        );
        assert_eq!(model.scrolling_body().position(), scrolling_position);
        assert_eq!(model.frozen_body().unwrap().position(), frozen_position);
        assert_eq!(model.scrolling_map, scrolling_map);
        assert_eq!(model.frozen_map, frozen_map);
        assert_eq!(model.demand_epoch, demand_epoch);
        assert!(Arc::ptr_eq(
            model.frame_projection.as_ref().unwrap(),
            &frame
        ));
        assert_eq!(
            model.presentation_error.as_ref().map(|error| &error.kind),
            Some(&TableErrorKind::InvalidSource),
        );
    }

    #[test]
    fn later_full_segment_failure_never_partially_adopts_the_candidate_bundle() {
        for fail_at in 0..16 {
            let (table, _calls, _snapshot_calls, _failure, _malformed, late_calls, late_fail_at) =
                probe_table(None);
            let data = Arc::clone(&table.data);
            let columns = Arc::clone(&table.columns);
            let mut harness =
                Harness::builder()
                    .legacy_pump()
                    .size(400.0, 240.0)
                    .build(move || {
                        Box::new(
                            Table::new(Arc::clone(&data), Arc::clone(&columns))
                                .frozen_columns(TableIndex::new(2))
                                .physics(ScrollPhysics::disabled())
                                .scrollbar_visibility(ScrollbarVisibility::Hidden),
                        ) as Box<dyn AnyView>
                    });
            harness.pump_until_idle();

            let (
                previous_scrolling,
                previous_frozen,
                previous_position,
                previous_frozen_position,
                previous_scrolling_map,
                previous_frozen_map,
                previous_frame,
                previous_demand_epoch,
                owner_id,
            ) = {
                let model = typed_probe_model(&mut harness);
                (
                    model
                        .scrolling_body()
                        .prepare_viewport(Size::new(240.0, 210.0), Instant::now())
                        .unwrap()
                        .columns,
                    model
                        .frozen_body()
                        .unwrap()
                        .prepare_viewport(Size::new(160.0, 210.0), Instant::now())
                        .unwrap()
                        .columns,
                    model.scrolling_body().viewport_state(),
                    model.frozen_body().unwrap().viewport_state(),
                    model.scrolling_map,
                    model.frozen_map,
                    Arc::clone(model.frame_projection.as_ref().unwrap()),
                    model.demand_epoch,
                    model.owner_id,
                )
            };

            late_calls.store(0, Ordering::Relaxed);
            late_fail_at.store(fail_at, Ordering::Relaxed);
            {
                let registry = harness.container_mut().dirty_registry();
                registry.record_layout_changed(owner_id);
                registry.mark_dirty_with_kind(owner_id, kui::component::DirtyKind::Paint);
            }
            harness.pump();
            if typed_probe_model(&mut harness).presentation_error.is_none() {
                continue;
            }
            late_fail_at.store(usize::MAX, Ordering::Relaxed);
            let model = typed_probe_model(&mut harness);
            let current_scrolling = model
                .scrolling_body()
                .prepare_viewport(Size::new(240.0, 210.0), Instant::now())
                .unwrap()
                .columns;
            let current_frozen = model
                .frozen_body()
                .unwrap()
                .prepare_viewport(Size::new(160.0, 210.0), Instant::now())
                .unwrap()
                .columns;
            assert!(
                current_scrolling.same_state(&previous_scrolling),
                "failure at full scrolling-segment query {fail_at} partially replaced the scrolling axis; surfaced={:?}",
                model.presentation_error,
            );
            assert!(
                current_frozen.same_state(&previous_frozen),
                "failure at full scrolling-segment query {fail_at} partially replaced the frozen axis",
            );
            assert_eq!(model.scrolling_body().viewport_state(), previous_position);
            assert_eq!(
                model.frozen_body().unwrap().viewport_state(),
                previous_frozen_position,
            );
            assert_eq!(model.scrolling_map, previous_scrolling_map);
            assert_eq!(model.frozen_map, previous_frozen_map);
            assert!(Arc::ptr_eq(
                model.frame_projection.as_ref().unwrap(),
                &previous_frame,
            ));
            assert_eq!(model.demand_epoch, previous_demand_epoch);
        }
    }

    #[test]
    fn failed_frozen_addition_keeps_the_previous_child_topology() {
        for fail_at in 0..16 {
            let (table, _calls, _snapshot_calls, _failure, _malformed, late_calls, late_fail_at) =
                probe_table(None);
            let env = Environment::new();
            let mut build = BuildContext::new(&env);
            let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
            let mut owner = LayoutOwner::new();
            let transaction = Transaction::default();
            let mut layout = LayoutCtx::for_test(&mut owner, &env, &transaction);
            let constraints = BoxConstraints::tight(Size::new(400.0, 240.0));
            Element::layout(&mut model, constraints, &mut layout);
            assert!(!model.has_frozen_children);
            assert_eq!(model.children.len(), 2);

            model.config.frozen_columns = TableIndex::new(2);
            late_calls.store(0, Ordering::Relaxed);
            late_fail_at.store(fail_at, Ordering::Relaxed);
            Element::layout(&mut model, constraints, &mut layout);
            if model.presentation_error.is_none() {
                continue;
            }

            assert!(
                !model.has_frozen_children,
                "failure at full scrolling-segment query {fail_at} exposed a frozen topology"
            );
            assert_eq!(
                model.children.len(),
                2,
                "failure at full scrolling-segment query {fail_at} inserted partial peers"
            );
            assert_eq!(model.frozen_map.count(), TableIndex::ZERO);
            assert!(model.applied_frozen_axis.is_none());
        }
    }

    #[test]
    fn row_measurement_fold_rejects_invalid_extents_instead_of_dropping_them() {
        for (extent, expected) in [
            (f64::NAN, AxisGeometryError::NonFiniteExtent),
            (f64::INFINITY, AxisGeometryError::NonFiniteExtent),
            (-1.0, AxisGeometryError::NegativeExtent),
            (0.0, AxisGeometryError::ZeroExtent),
        ] {
            let mut measurements = vec![AxisMeasurement {
                index: TableIndex::ZERO,
                extent,
            }];
            assert_eq!(fold_row_measurements(&mut measurements), Err(expected));
        }
    }

    #[test]
    fn only_stale_row_metric_publication_is_retryable() {
        assert!(matches!(
            classify_row_metric_publication_failure(AxisGeometryError::StaleSnapshot),
            RowMetricPublicationFailure::Retry,
        ));
        for error in [
            AxisGeometryError::CountMismatch,
            AxisGeometryError::LineageMismatch,
            AxisGeometryError::UnrepresentableDistance,
        ] {
            let RowMetricPublicationFailure::Invalid(error) =
                classify_row_metric_publication_failure(error)
            else {
                panic!("{error:?} must not be retried");
            };
            assert_eq!(error.kind, TableErrorKind::InvalidSource);
        }
    }

    #[test]
    fn removing_frozen_peers_folds_their_cumulative_diagnostics() {
        let (table, _calls, _snapshot_calls, _failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(None);
        let data = Arc::clone(&table.data);
        let columns = Arc::clone(&table.columns);
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(400.0, 240.0)
            .build(move || {
                Box::new(
                    Table::new(Arc::clone(&data), Arc::clone(&columns))
                        .frozen_columns(TableIndex::new(2)),
                ) as Box<dyn AnyView>
            });
        harness.pump_until_idle();
        let (before, owner_id) = {
            let model = typed_probe_model(&mut harness);
            (model.diagnostics, model.owner_id)
        };
        assert!(before.body_mounts > 0);
        assert!(before.header_mounts > 0);
        {
            let model = typed_probe_model(&mut harness);
            model.config.frozen_columns = TableIndex::ZERO;
        }
        {
            let registry = harness.container_mut().dirty_registry();
            registry.record_layout_changed(owner_id);
            registry.mark_dirty_with_kind(owner_id, kui::component::DirtyKind::Paint);
        }
        harness.pump();

        let after = typed_probe_model(&mut harness).diagnostics;
        assert!(after.body_mounts >= before.body_mounts);
        assert!(after.header_mounts >= before.header_mounts);
        assert!(after.body_unmounts >= before.body_unmounts);
        assert!(after.header_unmounts >= before.header_unmounts);
        assert!(after.sparse_metric_nodes <= before.sparse_metric_nodes);
        assert!(after.row_axis_range_sum_lookups <= 64);
        assert!(after.column_axis_range_sum_lookups <= 64);
        assert!(after.column_layout_snapshot_reads > before.column_layout_snapshot_reads);
    }

    #[test]
    fn demand_epoch_exhaustion_is_typed_invalid_source_and_never_wraps() {
        assert_eq!(
            next_demand_epoch(u64::MAX).unwrap_err().kind,
            TableErrorKind::InvalidSource
        );
        assert_eq!(next_demand_epoch(0).unwrap(), 1);
    }

    #[test]
    fn local_revision_exhaustion_replaces_the_grid_with_a_fresh_lineage() {
        let (table, _calls, _snapshot_calls, _failure, _malformed, _late_calls, _late_fail_at) =
            probe_table(None);
        let env = Environment::new();
        let mut build = BuildContext::new(&env);
        let mut model = TypedTableModel::new(&table, &mut build, ElementId::new());
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut model,
            BoxConstraints::tight(Size::new(400.0, 240.0)),
            &mut layout,
        );
        model
            .body_mut()
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(5), 3.0).unwrap(),
                columns: AxisPosition::new(TableIndex::new(2), 4.0).unwrap(),
            })
            .unwrap();
        let old_id = model.body().element_id();
        let position = model.body().position();
        model.grid_revision = u64::MAX;

        model
            .apply_body_content_update(GridChangeSet::reset(), &mut layout)
            .unwrap();

        assert_ne!(model.body().element_id(), old_id);
        assert_eq!(model.body().position(), position);
        assert_eq!(model.grid_revision, 1);
    }
}
