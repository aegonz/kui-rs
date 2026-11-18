//! Sparse, stable-keyed header realization for one Table column segment.
//!
//! A header is deliberately a retained rendering primitive, not an operation
//! controller. It consumes one immutable column frame and the exact
//! [`PreparedAxisViewport`] projected by the matching body. Pointer sessions,
//! source subscriptions, sort/resize/reorder dispatch, and scroll ownership
//! remain with the Table coordinator.

use std::sync::Arc;

use kui::accessibility::{AccessibilityNode, AccessibilityRole, AccessibilitySortDirection};
use kui::component::{
    Accessible, AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, Lifecycle,
    RebuildOutcome,
};
use kui::composites::{AxisGeometryError, AxisRange, PreparedAxisViewport, TableIndex};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::reactive::DirtyRegistry;
use kui::render::{BoxStyle, RenderContext};
use kui::scheduler::RedrawSignal;
use kui::state::StateStorage;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::accessibility::{
    SemanticBehavior, SemanticBehaviorState, TableCellSemantics, TableCellView,
};
use crate::layout::ColumnSegmentMap;
use crate::source::{
    ColumnCapabilities, ColumnMeasurement, ColumnRevisions, ColumnWidthKind, CommittedSort,
    DataRevisions, SortDirection, TableColumnDescriptor, TableColumnSnapshot, TableDataError,
    TableErrorKind, TableKey, TableLoadState,
};
use crate::table::TableStyle;

const RESIZE_GRIP_EXTENT: f32 = 8.0;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum HeaderPlaceholderIdentityKind {
    Loading,
    Stale,
    Empty,
    Error,
    Invalid,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum HeaderIdentity<ColumnKey: TableKey> {
    Ready(ColumnKey),
    Placeholder {
        stamp: HeaderCoordinateRevisionStamp,
        index: TableIndex,
        kind: HeaderPlaceholderIdentityKind,
    },
}

/// Structural stamp for a coordinate-scoped header placeholder. Content and
/// metrics publications preserve the logical coordinate; data ordering/
/// universe and column order/schema reinterpret it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct HeaderCoordinateRevisionStamp {
    pub(crate) data_ordering: u64,
    pub(crate) data_universe: u64,
    pub(crate) column_order: u64,
    pub(crate) column_schema: u64,
}

impl From<ColumnRevisions> for HeaderCoordinateRevisionStamp {
    fn from(revisions: ColumnRevisions) -> Self {
        Self {
            data_ordering: 0,
            data_universe: 0,
            column_order: revisions.order,
            column_schema: revisions.schema,
        }
    }
}

impl HeaderCoordinateRevisionStamp {
    const fn from_revisions(data: DataRevisions, columns: ColumnRevisions) -> Self {
        Self {
            data_ordering: data.ordering,
            data_universe: data.universe,
            column_order: columns.order,
            column_schema: columns.schema,
        }
    }
}

/// Bounded union of ready stable keys projected for both frozen and scrolling
/// header windows. Table constructs one instance per frame so duplicate
/// ownership is globally correct even when the collision straddles the frozen
/// boundary.
#[derive(Clone, Debug)]
pub(crate) struct HeaderReadyKeyOwners<ColumnKey: TableKey> {
    first_by_key: FxHashMap<ColumnKey, TableIndex>,
}

impl<ColumnKey: TableKey> Default for HeaderReadyKeyOwners<ColumnKey> {
    fn default() -> Self {
        Self {
            first_by_key: FxHashMap::default(),
        }
    }
}

impl<ColumnKey: TableKey> HeaderReadyKeyOwners<ColumnKey> {
    pub(crate) fn from_projected(
        projected: impl IntoIterator<Item = (ColumnKey, TableIndex)>,
    ) -> Self {
        let mut owners = Self::default();
        for (key, index) in projected {
            owners
                .first_by_key
                .entry(key)
                .and_modify(|first| *first = (*first).min(index))
                .or_insert(index);
        }
        owners
    }

    fn record(&mut self, key: ColumnKey, index: TableIndex) {
        self.first_by_key
            .entry(key)
            .and_modify(|first| *first = (*first).min(index))
            .or_insert(index);
    }

    fn first(&self, key: &ColumnKey) -> Option<TableIndex> {
        self.first_by_key.get(key).copied()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HeaderInvalidReason {
    MismatchedDescriptor,
    DuplicateReadyKey { first: TableIndex },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HeaderPlaceholderKind {
    Loading,
    Stale,
    Empty,
    Error(TableDataError),
    Invalid(HeaderInvalidReason),
}

pub(crate) struct HeaderPlaceholderContext<'a> {
    pub(crate) global_column: TableIndex,
    pub(crate) local_column: TableIndex,
    pub(crate) kind: &'a HeaderPlaceholderKind,
}

type HeaderPlaceholderBuilder =
    Arc<dyn for<'a> Fn(HeaderPlaceholderContext<'a>) -> Box<dyn AnyView> + Send + Sync + 'static>;

type HeaderAccessibilityAction<ColumnKey> =
    Arc<dyn Fn(ColumnKey, TableIndex, ColumnCapabilities) -> bool + Send + Sync>;

pub(crate) struct HeaderAccessibilityCoordinator<ColumnKey: TableKey> {
    action: Arc<RwLock<Option<HeaderAccessibilityAction<ColumnKey>>>>,
    active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>,
}

impl<ColumnKey: TableKey> Clone for HeaderAccessibilityCoordinator<ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            action: Arc::clone(&self.action),
            active: Arc::clone(&self.active),
        }
    }
}

impl<ColumnKey: TableKey> HeaderAccessibilityCoordinator<ColumnKey> {
    pub(crate) fn new(active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>) -> Self {
        Self {
            action: Arc::new(RwLock::new(None)),
            active,
        }
    }

    pub(crate) fn set_action(&self, action: HeaderAccessibilityAction<ColumnKey>) {
        *self.action.write() = Some(action);
    }

    fn available(&self, capabilities: ColumnCapabilities) -> bool {
        capabilities.sortable && self.action.read().is_some()
    }

    fn invoke(&self, key: ColumnKey, column: TableIndex, capabilities: ColumnCapabilities) -> bool {
        let action = self.action.read().clone();
        action.is_some_and(|action| action(key, column, capabilities))
    }

    fn is_selected(&self, column: TableIndex) -> bool {
        self.active
            .lock()
            .is_some_and(|(_, active_column)| active_column == column)
    }

    fn same_state(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.action, &other.action) && Arc::ptr_eq(&self.active, &other.active)
    }
}

struct HeaderSemanticBehavior<ColumnKey: TableKey> {
    coordinator: HeaderAccessibilityCoordinator<ColumnKey>,
    key: ColumnKey,
    column: TableIndex,
    capabilities: ColumnCapabilities,
    actionable: bool,
}

impl<ColumnKey: TableKey> SemanticBehaviorState for HeaderSemanticBehavior<ColumnKey> {
    fn is_selected(&self) -> bool {
        self.coordinator.is_selected(self.column)
    }

    fn is_active(&self) -> bool {
        self.coordinator.is_selected(self.column)
    }

    fn is_action_available(&self) -> bool {
        self.actionable && self.coordinator.available(self.capabilities)
    }

    fn invoke_action(&self) -> bool {
        self.actionable
            && self
                .coordinator
                .invoke(self.key.clone(), self.column, self.capabilities)
    }
}

/// One immutable header input frame. The snapshot and committed sort index are
/// the exact values captured by the owning Table frame.
pub(crate) struct HeaderFrame<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    snapshot: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
    data_revisions: DataRevisions,
    committed_sort: CommittedSort<ColumnKey>,
    placeholder: HeaderPlaceholderBuilder,
    placeholder_is_default: bool,
    ready_key_owners: Arc<HeaderReadyKeyOwners<ColumnKey>>,
    projected: Option<Arc<FxHashMap<TableIndex, HeaderProjectedColumn<CellInput, ColumnKey>>>>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    source_read_observer: Arc<dyn Fn() + Send + Sync>,
    accessibility: Option<HeaderAccessibilityCoordinator<ColumnKey>>,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Clone
    for HeaderFrame<CellInput, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            snapshot: Arc::clone(&self.snapshot),
            data_revisions: self.data_revisions,
            committed_sort: self.committed_sort.clone(),
            placeholder: Arc::clone(&self.placeholder),
            placeholder_is_default: self.placeholder_is_default,
            ready_key_owners: Arc::clone(&self.ready_key_owners),
            projected: self.projected.clone(),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            source_read_observer: Arc::clone(&self.source_read_observer),
            accessibility: self.accessibility.clone(),
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> HeaderFrame<CellInput, ColumnKey> {
    pub(crate) fn new(
        snapshot: Arc<dyn TableColumnSnapshot<CellInput, ColumnKey>>,
        committed_sort: CommittedSort<ColumnKey>,
        data_revisions: DataRevisions,
    ) -> Self {
        Self {
            snapshot,
            data_revisions,
            committed_sort,
            placeholder: Arc::new(|context| {
                let _coordinate = (context.global_column, context.local_column);
                let label = match context.kind {
                    HeaderPlaceholderKind::Loading => "Loading",
                    HeaderPlaceholderKind::Stale => "Stale column",
                    HeaderPlaceholderKind::Empty => "Empty",
                    HeaderPlaceholderKind::Error(error) => error.message.as_ref(),
                    HeaderPlaceholderKind::Invalid(HeaderInvalidReason::MismatchedDescriptor) => {
                        "Invalid column"
                    }
                    HeaderPlaceholderKind::Invalid(HeaderInvalidReason::DuplicateReadyKey {
                        ..
                    }) => "Duplicate column",
                };
                Box::new(kui::component::primitives::TextView::new(label.to_owned()))
                    as Box<dyn AnyView>
            }),
            placeholder_is_default: true,
            ready_key_owners: Arc::new(HeaderReadyKeyOwners::default()),
            projected: None,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            source_read_observer: Arc::new(|| {}),
            accessibility: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_placeholder_builder(
        mut self,
        builder: impl for<'a> Fn(HeaderPlaceholderContext<'a>) -> Box<dyn AnyView>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.placeholder = Arc::new(builder);
        self.placeholder_is_default = false;
        self
    }

    pub(crate) fn with_ready_key_owners(
        mut self,
        owners: Arc<HeaderReadyKeyOwners<ColumnKey>>,
    ) -> Self {
        self.ready_key_owners = owners;
        self
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn with_projection(
        mut self,
        projected: Arc<FxHashMap<TableIndex, HeaderProjectedColumn<CellInput, ColumnKey>>>,
        source_read_observer: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        self.projected = Some(projected);
        self.source_read_observer = source_read_observer;
        self
    }

    #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
    pub(crate) fn with_projection(
        mut self,
        projected: Arc<FxHashMap<TableIndex, HeaderProjectedColumn<CellInput, ColumnKey>>>,
    ) -> Self {
        self.projected = Some(projected);
        self
    }

    pub(crate) fn with_accessibility(
        mut self,
        accessibility: HeaderAccessibilityCoordinator<ColumnKey>,
    ) -> Self {
        self.accessibility = Some(accessibility);
        self
    }

    fn revisions(&self) -> ColumnRevisions {
        self.snapshot.revisions()
    }

    fn same_placeholder_policy(&self, other: &Self) -> bool {
        (self.placeholder_is_default && other.placeholder_is_default)
            || (self.placeholder_is_default == other.placeholder_is_default
                && Arc::ptr_eq(&self.placeholder, &other.placeholder))
    }

    fn same_render_inputs(&self, other: &Self) -> bool {
        let revisions = self.revisions();
        let other_revisions = other.revisions();
        Arc::ptr_eq(&self.snapshot, &other.snapshot)
            && self.data_revisions.ordering == other.data_revisions.ordering
            && self.data_revisions.universe == other.data_revisions.universe
            && revisions.content == other_revisions.content
            && revisions.order == other_revisions.order
            && revisions.schema == other_revisions.schema
            && self.committed_sort.same_state(&other.committed_sort)
            && self.same_placeholder_policy(other)
            && match (&self.accessibility, &other.accessibility) {
                (Some(left), Some(right)) => left.same_state(right),
                (None, None) => true,
                (Some(_), None) | (None, Some(_)) => false,
            }
            && (Arc::ptr_eq(&self.ready_key_owners, &other.ready_key_owners)
                || self.ready_key_owners.first_by_key == other.ready_key_owners.first_by_key)
    }
}

#[derive(Clone)]
pub(crate) enum HeaderProjectedColumn<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    Loaded {
        key: ColumnKey,
        descriptor: Arc<TableColumnDescriptor<CellInput, ColumnKey>>,
        actionable: bool,
    },
    Placeholder(HeaderPlaceholderKind),
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey>
    HeaderProjectedColumn<CellInput, ColumnKey>
{
    pub(crate) fn from_states(
        key: TableLoadState<ColumnKey>,
        descriptor: TableLoadState<Arc<TableColumnDescriptor<CellInput, ColumnKey>>>,
    ) -> Self {
        match (key, descriptor) {
            (TableLoadState::Ready(key), TableLoadState::Ready(descriptor))
                if descriptor.key() == &key =>
            {
                Self::Loaded {
                    key,
                    descriptor,
                    actionable: true,
                }
            }
            (TableLoadState::Ready(key), TableLoadState::Stale(descriptor))
                if descriptor.key() == &key =>
            {
                Self::Loaded {
                    key,
                    descriptor,
                    actionable: false,
                }
            }
            (TableLoadState::Error(error), _) | (_, TableLoadState::Error(error)) => {
                Self::Placeholder(HeaderPlaceholderKind::Error(error))
            }
            (TableLoadState::Loading, _) | (_, TableLoadState::Loading) => {
                Self::Placeholder(HeaderPlaceholderKind::Loading)
            }
            (TableLoadState::Stale(_), _) => Self::Placeholder(HeaderPlaceholderKind::Stale),
            (TableLoadState::Empty, TableLoadState::Empty) => {
                Self::Placeholder(HeaderPlaceholderKind::Empty)
            }
            _ => Self::Placeholder(HeaderPlaceholderKind::Invalid(
                HeaderInvalidReason::MismatchedDescriptor,
            )),
        }
    }

    fn resolved(&self) -> ResolvedHeader<CellInput, ColumnKey> {
        match self {
            Self::Loaded {
                key,
                descriptor,
                actionable,
            } => ResolvedHeader::Loaded {
                key: key.clone(),
                descriptor: Arc::clone(descriptor),
                actionable: *actionable,
            },
            Self::Placeholder(kind) => ResolvedHeader::Placeholder(kind.clone()),
        }
    }
}

#[derive(Clone, Debug)]
struct HeaderSlotRecord<ColumnKey: TableKey> {
    global: TableIndex,
    local: TableIndex,
    identity: HeaderIdentity<ColumnKey>,
    key: Option<ColumnKey>,
    actionable: bool,
    capabilities: ColumnCapabilities,
    intrinsic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HeaderGrip {
    pub(crate) bounds: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeaderHitCandidate<ColumnKey: TableKey> {
    pub(crate) key: ColumnKey,
    pub(crate) global_column: TableIndex,
    pub(crate) local_column: TableIndex,
    pub(crate) capabilities: ColumnCapabilities,
    pub(crate) bounds: Rect,
    pub(crate) grip: Option<HeaderGrip>,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HeaderDiagnosticsSnapshot {
    pub(crate) realized: usize,
    pub(crate) mounts: u64,
    pub(crate) unmounts: u64,
    pub(crate) reconciles: u64,
    pub(crate) duplicate_ready_keys: u64,
    pub(crate) last_candidates: usize,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Default)]
struct HeaderDiagnostics {
    snapshot: HeaderDiagnosticsSnapshot,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
impl HeaderDiagnostics {
    fn checked_add(target: &mut u64, amount: u64, label: &'static str) {
        *target = target
            .checked_add(amount)
            .unwrap_or_else(|| panic!("header diagnostic counter exhausted: {label}"));
    }

    fn note_mount(&mut self) {
        Self::checked_add(&mut self.snapshot.mounts, 1, "mounts");
    }

    fn note_unmount(&mut self) {
        Self::checked_add(&mut self.snapshot.unmounts, 1, "unmounts");
    }

    fn note_reconcile(&mut self, candidates: usize) {
        Self::checked_add(&mut self.snapshot.reconciles, 1, "reconciles");
        self.snapshot.last_candidates = candidates;
    }

    fn note_duplicate(&mut self) {
        Self::checked_add(
            &mut self.snapshot.duplicate_ready_keys,
            1,
            "duplicate ready keys",
        );
    }
}

#[derive(Clone)]
enum ResolvedHeader<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    Loaded {
        key: ColumnKey,
        descriptor: Arc<TableColumnDescriptor<CellInput, ColumnKey>>,
        actionable: bool,
    },
    Placeholder(HeaderPlaceholderKind),
}

struct DesiredHeader<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    global: TableIndex,
    local: TableIndex,
    identity: HeaderIdentity<ColumnKey>,
    resolved: ResolvedHeader<CellInput, ColumnKey>,
}

/// Independent owners for one retained header key. Owner bits keep refreshes
/// idempotent and prevent resize/reorder cleanup from releasing an active-cell
/// descriptor (or active-cell movement from releasing an operation target).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeaderPinOwner {
    Interaction,
    ActiveCell,
}

impl HeaderPinOwner {
    const fn bit(self) -> u8 {
        match self {
            Self::Interaction => 1,
            Self::ActiveCell => 2,
        }
    }
}

/// Sparse retained header for exactly one frozen or scrolling column segment.
pub(crate) struct HeaderElement<CellInput: Send + Sync + 'static, ColumnKey: TableKey> {
    id: ElementId,
    frame: HeaderFrame<CellInput, ColumnKey>,
    segment: ColumnSegmentMap,
    viewport: Option<PreparedAxisViewport>,
    height: f32,
    style: TableStyle,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    local_to_slot: FxHashMap<TableIndex, usize>,
    identity_to_slot: FxHashMap<HeaderIdentity<ColumnKey>, usize>,
    slots: Vec<HeaderSlotRecord<ColumnKey>>,
    pinned: FxHashMap<ColumnKey, u8>,
    retirement_batch: Vec<ElementNode>,
    intrinsic_measurements: Vec<ColumnMeasurement<ColumnKey>>,
    drop_indicator_x: Option<f32>,
    mount_ctx: Option<MountContext>,
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
    redraw_signal: Option<RedrawSignal>,
    dirty: DirtyFlags,
    needs_reconcile: bool,
    rebuild_retained: bool,
    hard_reset_pending: bool,
    order_changed: bool,
    last_error: Option<TableDataError>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    diagnostics: HeaderDiagnostics,
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> HeaderElement<CellInput, ColumnKey> {
    pub(crate) fn new(
        frame: HeaderFrame<CellInput, ColumnKey>,
        segment: ColumnSegmentMap,
        height: f32,
        style: TableStyle,
        ctx: &BuildContext,
    ) -> Result<Self, TableDataError> {
        if !height.is_finite() || height < 0.0 {
            return Err(TableDataError::invalid(
                "header height must be finite and nonnegative",
            ));
        }
        Ok(Self {
            id: ElementId::new(),
            frame,
            segment,
            viewport: None,
            height,
            style,
            children: Vec::new(),
            child_bounds: Vec::new(),
            local_to_slot: FxHashMap::default(),
            identity_to_slot: FxHashMap::default(),
            slots: Vec::new(),
            pinned: FxHashMap::default(),
            retirement_batch: Vec::new(),
            intrinsic_measurements: Vec::new(),
            drop_indicator_x: None,
            mount_ctx: None,
            state_storage: ctx.state_storage().cloned(),
            dirty_registry: ctx.dirty_registry().cloned(),
            redraw_signal: ctx.redraw_signal().cloned(),
            dirty: DirtyFlags::needs_rebuild(),
            needs_reconcile: true,
            rebuild_retained: true,
            hard_reset_pending: false,
            order_changed: false,
            last_error: None,
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics: HeaderDiagnostics::default(),
        })
    }

    pub(crate) fn set_frame(
        &mut self,
        frame: HeaderFrame<CellInput, ColumnKey>,
        segment: ColumnSegmentMap,
    ) {
        let previous_revisions = self.frame.revisions();
        let revisions = frame.revisions();
        let segment_changed = self.segment != segment;
        let schema_changed = previous_revisions.schema != revisions.schema;
        self.order_changed = previous_revisions.order != revisions.order;
        self.rebuild_retained |= !self.frame.same_render_inputs(&frame);
        self.hard_reset_pending |= segment_changed || schema_changed;
        self.needs_reconcile |= self.rebuild_retained || self.hard_reset_pending;
        self.frame = frame;
        self.segment = segment;
        self.dirty.mark_layout();
    }

    pub(crate) fn set_height(&mut self, height: f32) -> Result<(), TableDataError> {
        if !height.is_finite() || height < 0.0 {
            return Err(TableDataError::invalid(
                "header height must be finite and nonnegative",
            ));
        }
        if self.height.to_bits() != height.to_bits() {
            self.height = height;
            self.dirty.mark_layout();
        }
        Ok(())
    }

    pub(crate) fn set_style(&mut self, style: TableStyle) {
        if self.style != style {
            self.style = style;
            self.dirty.mark_paint();
        }
    }

    pub(crate) fn set_viewport(
        &mut self,
        viewport: PreparedAxisViewport,
    ) -> Result<(), TableDataError> {
        validate_viewport(&viewport, self.segment)?;
        let window_changed = self.viewport.as_ref().is_none_or(|previous| {
            previous.window != viewport.window || !previous.metrics.same_state(&viewport.metrics)
        });
        let geometry_changed = self.viewport.as_ref().is_none_or(|previous| {
            previous.position != viewport.position
                || previous.viewport_extent.to_bits() != viewport.viewport_extent.to_bits()
                || !previous.metrics.same_state(&viewport.metrics)
        });
        self.viewport = Some(viewport);
        self.needs_reconcile |= window_changed;
        if geometry_changed {
            self.dirty.mark_layout();
        }
        Ok(())
    }

    pub(crate) fn pin_key(&mut self, key: ColumnKey, owner: HeaderPinOwner) {
        let owners = self.pinned.entry(key).or_default();
        let was_unpinned = *owners == 0;
        *owners |= owner.bit();
        self.needs_reconcile |= was_unpinned;
    }

    pub(crate) fn unpin_key(&mut self, key: &ColumnKey, owner: HeaderPinOwner) {
        let Some(owners) = self.pinned.get_mut(key) else {
            return;
        };
        *owners &= !owner.bit();
        if *owners == 0 {
            self.pinned.remove(key);
            self.needs_reconcile = true;
        }
    }

    pub(crate) fn clear_pins(&mut self) {
        if !self.pinned.is_empty() {
            self.pinned.clear();
            self.needs_reconcile = true;
        }
    }

    pub(crate) fn is_pinned(&self, key: &ColumnKey) -> bool {
        self.pinned.contains_key(key)
    }

    pub(crate) fn is_pinned_by(&self, key: &ColumnKey, owner: HeaderPinOwner) -> bool {
        self.pinned
            .get(key)
            .is_some_and(|owners| owners & owner.bit() != 0)
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn pinned_count(&self) -> usize {
        self.pinned.len()
    }

    /// Exact unique-key count after replacing this segment's active-cell
    /// ownership while preserving any live resize/reorder ownership.
    pub(crate) fn prospective_active_pin_count(&self, key: Option<&ColumnKey>) -> usize {
        let interaction_keys = self
            .pinned
            .values()
            .filter(|owners| **owners & HeaderPinOwner::Interaction.bit() != 0)
            .count();
        interaction_keys
            + usize::from(key.is_some_and(|key| {
                self.pinned
                    .get(key)
                    .is_none_or(|owners| *owners & HeaderPinOwner::Interaction.bit() == 0)
            }))
    }

    pub(crate) fn append_pinned_ready_key_owners(
        &self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        owners: &mut HeaderReadyKeyOwners<ColumnKey>,
    ) {
        let order_is_current = self.frame.revisions().order == snapshot.revisions().order;
        for key in self.pinned.keys() {
            let retained = order_is_current
                .then(|| {
                    self.identity_to_slot
                        .get(&HeaderIdentity::Ready(key.clone()))
                        .and_then(|slot| self.slots.get(*slot))
                        .map(|record| record.global)
                })
                .flatten();
            if let Some(index) = snapshot.display_index_of(key).or(retained)
                && index < snapshot.column_count()
            {
                owners.record(key.clone(), index);
            }
        }
    }

    /// Sets no paint flag: nothing reads this header's own paint flag, and
    /// the table repaints the header with itself through the invalidation
    /// it reports for the change.
    pub(crate) fn set_drop_indicator(&mut self, x: Option<f32>) {
        let next = x.filter(|value| value.is_finite());
        if self.drop_indicator_x != next {
            self.drop_indicator_x = next;
        }
    }

    pub(crate) fn hit_candidate_at(&self, point: Point) -> Option<HeaderHitCandidate<ColumnKey>> {
        let viewport_extent = checked_local_f32(self.viewport.as_ref()?.viewport_extent)?;
        if viewport_extent <= 0.0
            || point.x < 0.0
            || point.x >= viewport_extent
            || point.y < 0.0
            || point.y >= self.height
        {
            return None;
        }
        self.slots
            .iter()
            .zip(self.child_bounds.iter())
            .rev()
            .find_map(|(record, bounds)| {
                let key = record.key.as_ref()?;
                if !record.actionable || !bounds.contains(point) {
                    return None;
                }
                let grip_bounds = Rect::from_xywh(
                    (bounds.right() - RESIZE_GRIP_EXTENT / 2.0).max(bounds.left()),
                    bounds.top(),
                    RESIZE_GRIP_EXTENT.min(bounds.width() + RESIZE_GRIP_EXTENT / 2.0),
                    bounds.height(),
                );
                let grip = (record.capabilities.resize_bounds.is_some()
                    && grip_bounds.contains(point))
                .then_some(HeaderGrip {
                    bounds: grip_bounds,
                });
                Some(HeaderHitCandidate {
                    key: key.clone(),
                    global_column: record.global,
                    local_column: record.local,
                    capabilities: record.capabilities,
                    bounds: *bounds,
                    grip,
                })
            })
    }

    pub(crate) fn take_intrinsic_measurements(&mut self) -> Vec<ColumnMeasurement<ColumnKey>> {
        std::mem::take(&mut self.intrinsic_measurements)
    }

    pub(crate) fn take_error(&mut self) -> Option<TableDataError> {
        self.last_error.take()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn diagnostics_snapshot(&self) -> HeaderDiagnosticsSnapshot {
        let mut snapshot = self.diagnostics.snapshot;
        snapshot.realized = self.slots.len();
        snapshot
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn retained_window_capacity(&self) -> usize {
        self.viewport.as_ref().map_or(0, |viewport| {
            usize::try_from(viewport.window.predicted.len()).unwrap_or(usize::MAX)
        })
    }

    /// The context the header describes its cells with while it lays out.
    ///
    /// A mounted header hands it the window's scheduler: a retained cell
    /// whose content changes with an animation starts that animation from
    /// this context, and without a scheduler the change would jump.
    fn layout_build_context<'a>(
        &self,
        environment: &'a kui::environment::Environment,
    ) -> BuildContext<'a> {
        let mut ctx = match (
            self.state_storage.as_ref(),
            self.dirty_registry.as_ref(),
            self.redraw_signal.as_ref(),
        ) {
            (Some(storage), Some(registry), Some(signal)) => BuildContext::with_state_support(
                environment,
                Arc::clone(registry),
                Arc::clone(storage),
                signal.clone(),
            ),
            _ => BuildContext::new(environment),
        };
        if let Some(mount) = self.mount_ctx.as_ref() {
            ctx.set_scheduler(Arc::clone(mount.scheduler()));
        }
        ctx
    }

    fn reconcile(&mut self, ctx: &mut BuildContext) -> Result<RebuildOutcome, TableDataError> {
        if !self.needs_reconcile {
            return Ok(RebuildOutcome::NoChange);
        }
        let Some(viewport) = self.viewport.clone() else {
            return Ok(RebuildOutcome::NoChange);
        };
        validate_viewport(&viewport, self.segment)?;

        let true_zero = self.frame.snapshot.column_count() == TableIndex::ZERO;
        if true_zero {
            let changed = self.teardown_all(ctx);
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            self.diagnostics.note_reconcile(0);
            self.finish_reconcile();
            return Ok(if changed {
                RebuildOutcome::StructureChanged
            } else {
                RebuildOutcome::NoChange
            });
        }

        if viewport.viewport_extent == 0.0 {
            // A zero-width probe has no geometry with which to reconcile a
            // structural source update. Keep the retained tree and, crucially,
            // leave the pending reconcile flags intact so the new topology is
            // applied exactly once when a usable viewport returns.
            return Ok(RebuildOutcome::NoChange);
        }

        let desired = self.prepare_desired_headers(&viewport)?;

        let mut merged = RebuildOutcome::NoChange;
        if self.hard_reset_pending && self.teardown_all(ctx) {
            merged = RebuildOutcome::StructureChanged;
        }

        let mut desired_identities = FxHashSet::default();
        let rebuild_retained = self.rebuild_retained;
        let mut retired = std::mem::take(&mut self.retirement_batch);
        retired.clear();

        for desired in desired {
            desired_identities.insert(desired.identity.clone());
            if let Some(slot) = self.identity_to_slot.get(&desired.identity).copied() {
                self.slots[slot] = slot_record(&desired);
                if rebuild_retained {
                    let view = build_header_view(&self.frame, &desired);
                    if let Some(outcome) = view.rebuild_any(self.children[slot].as_mut(), ctx) {
                        merged = merged.merge(outcome);
                    } else {
                        let mut fresh = view.build_any(ctx);
                        if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                            mount_ctx.mount_tree(fresh.as_mut());
                        }
                        retired.push(std::mem::replace(&mut self.children[slot], fresh));
                        #[cfg(any(
                            test,
                            feature = "test-introspection",
                            feature = "bench-internals"
                        ))]
                        {
                            self.diagnostics.note_mount();
                            self.diagnostics.note_unmount();
                        }
                        merged = RebuildOutcome::StructureChanged;
                    }
                }
                continue;
            }

            let view = build_header_view(&self.frame, &desired);
            let mut node = view.build_any(ctx);
            if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                mount_ctx.mount_tree(node.as_mut());
            }
            let slot = self.slots.len();
            self.children.push(node);
            self.child_bounds.push(Rect::ZERO);
            self.slots.push(slot_record(&desired));
            self.identity_to_slot.insert(desired.identity, slot);
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            self.diagnostics.note_mount();
            merged = RebuildOutcome::StructureChanged;
        }

        for slot in (0..self.slots.len()).rev() {
            if desired_identities.contains(&self.slots[slot].identity) {
                continue;
            }
            self.remove_slot_into(slot, &mut retired);
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            self.diagnostics.note_unmount();
            merged = RebuildOutcome::StructureChanged;
        }
        self.rebuild_maps();

        if !retired.is_empty() {
            ctx.unmount_trees(retired.iter_mut().map(ElementNode::as_mut));
            retired.clear();
        }
        self.retirement_batch = retired;
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.diagnostics.note_reconcile(desired_identities.len());
        self.finish_reconcile();
        Ok(merged)
    }

    fn prepare_desired_headers(
        &mut self,
        viewport: &PreparedAxisViewport,
    ) -> Result<Vec<DesiredHeader<CellInput, ColumnKey>>, TableDataError> {
        let capacity = usize::try_from(viewport.window.predicted.len())
            .unwrap_or(usize::MAX)
            .min(self.slots.len().saturating_add(32))
            .saturating_add(self.pinned.len());
        let mut candidate_coordinates = Vec::with_capacity(capacity);
        let mut coordinate_set = FxHashSet::default();
        let mut pinned_coordinates = FxHashSet::default();
        let mut local = viewport.window.predicted.start();
        while local < viewport.window.predicted.end_exclusive() {
            let global = self
                .segment
                .to_global(local)
                .map_err(header_geometry_error)?;
            if global >= self.frame.snapshot.column_count() {
                return Err(TableDataError::invalid(
                    "header segment exceeds the immutable column snapshot",
                ));
            }
            coordinate_set.insert(global);
            candidate_coordinates.push((global, local));
            local = local.checked_add(1).map_err(header_geometry_error)?;
        }

        for key in self.pinned.keys() {
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            (self.frame.source_read_observer)();
            let retained = (!self.order_changed)
                .then(|| {
                    self.identity_to_slot
                        .get(&HeaderIdentity::Ready(key.clone()))
                        .and_then(|slot| self.slots.get(*slot))
                        .map(|record| record.global)
                })
                .flatten();
            let Some(global) = self.frame.snapshot.display_index_of(key).or(retained) else {
                continue;
            };
            let Some(local) = self.segment.to_local(global) else {
                continue;
            };
            pinned_coordinates.insert(global);
            if global < self.frame.snapshot.column_count() && coordinate_set.insert(global) {
                candidate_coordinates.push((global, local));
            }
        }
        candidate_coordinates.sort_unstable_by_key(|(global, _)| *global);
        Ok(self.resolve_desired_headers(candidate_coordinates, &pinned_coordinates))
    }

    fn resolve_desired_headers(
        &mut self,
        candidate_coordinates: Vec<(TableIndex, TableIndex)>,
        pinned_coordinates: &FxHashSet<TableIndex>,
    ) -> Vec<DesiredHeader<CellInput, ColumnKey>> {
        let mut desired = Vec::with_capacity(candidate_coordinates.len());
        let mut first_by_key = FxHashMap::<ColumnKey, TableIndex>::default();
        let coordinate_stamp = HeaderCoordinateRevisionStamp::from_revisions(
            self.frame.data_revisions,
            self.frame.revisions(),
        );
        for (global, local) in candidate_coordinates {
            let mut resolved = if let Some(projected) = self
                .frame
                .projected
                .as_ref()
                .and_then(|projected| projected.get(&global))
            {
                projected.resolved()
            } else if self.frame.projected.is_some() && !pinned_coordinates.contains(&global) {
                ResolvedHeader::Placeholder(HeaderPlaceholderKind::Invalid(
                    HeaderInvalidReason::MismatchedDescriptor,
                ))
            } else {
                #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                {
                    (self.frame.source_read_observer)();
                    (self.frame.source_read_observer)();
                }
                resolve_header(&*self.frame.snapshot, global)
            };
            if let ResolvedHeader::Loaded { key, .. } = &resolved {
                let first = self
                    .frame
                    .ready_key_owners
                    .first(key)
                    .or_else(|| first_by_key.get(key).copied());
                if let Some(first) = first.filter(|first| *first != global) {
                    resolved = ResolvedHeader::Placeholder(HeaderPlaceholderKind::Invalid(
                        HeaderInvalidReason::DuplicateReadyKey { first },
                    ));
                    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
                    self.diagnostics.note_duplicate();
                } else {
                    first_by_key
                        .entry(key.clone())
                        .and_modify(|first| *first = (*first).min(global))
                        .or_insert(global);
                }
            }
            let identity = match &resolved {
                ResolvedHeader::Loaded { key, .. } => HeaderIdentity::Ready(key.clone()),
                ResolvedHeader::Placeholder(kind) => HeaderIdentity::Placeholder {
                    stamp: coordinate_stamp,
                    index: global,
                    kind: placeholder_identity_kind(kind),
                },
            };
            desired.push(DesiredHeader {
                global,
                local,
                identity,
                resolved,
            });
        }
        desired
    }

    fn finish_reconcile(&mut self) {
        self.needs_reconcile = false;
        self.rebuild_retained = false;
        self.hard_reset_pending = false;
        self.order_changed = false;
        self.dirty.mark_layout();
    }

    fn teardown_all(&mut self, ctx: &BuildContext) -> bool {
        if self.children.is_empty() {
            self.local_to_slot.clear();
            self.identity_to_slot.clear();
            self.slots.clear();
            self.child_bounds.clear();
            return false;
        }
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        let removed = self.children.len();
        let mut retired = std::mem::take(&mut self.retirement_batch);
        retired.clear();
        retired.append(&mut self.children);
        ctx.unmount_trees(retired.iter_mut().map(ElementNode::as_mut));
        retired.clear();
        self.retirement_batch = retired;
        self.child_bounds.clear();
        self.slots.clear();
        self.local_to_slot.clear();
        self.identity_to_slot.clear();
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        for _ in 0..removed {
            self.diagnostics.note_unmount();
        }
        true
    }

    fn remove_slot_into(&mut self, slot: usize, retired: &mut Vec<ElementNode>) {
        let last = self.slots.len() - 1;
        if slot != last {
            self.children.swap(slot, last);
            self.child_bounds.swap(slot, last);
            self.slots.swap(slot, last);
        }
        retired.push(self.children.pop().expect("header slot child exists"));
        self.child_bounds.pop();
        self.slots.pop();
    }

    fn rebuild_maps(&mut self) {
        self.local_to_slot.clear();
        self.identity_to_slot.clear();
        for (slot, record) in self.slots.iter().enumerate() {
            self.local_to_slot.insert(record.local, slot);
            self.identity_to_slot.insert(record.identity.clone(), slot);
        }
    }

    fn refresh_bounds_and_measurements(&mut self, ctx: &mut LayoutCtx) {
        self.intrinsic_measurements.clear();
        let Some(viewport) = self.viewport.as_ref() else {
            return;
        };
        for slot in 0..self.slots.len() {
            let record = &self.slots[slot];
            let Ok(offset) = viewport
                .metrics
                .relative_offset(viewport.position, record.local)
            else {
                self.child_bounds[slot] = Rect::ZERO;
                continue;
            };
            let Ok(extent) = viewport.metrics.extent_at(record.local) else {
                self.child_bounds[slot] = Rect::ZERO;
                continue;
            };
            let Some(x) = checked_local_f32(offset) else {
                self.child_bounds[slot] = Rect::ZERO;
                continue;
            };
            let Some(width) = checked_local_f32(extent) else {
                self.child_bounds[slot] = Rect::ZERO;
                continue;
            };
            let child_size = ctx.layout_child(
                &mut self.children[slot],
                BoxConstraints::tight(Size::new(width, self.height)),
                true,
            );
            self.child_bounds[slot] = Rect::new(Point::new(x, 0.0), child_size);
            if record.intrinsic
                && let Some(key) = record.key.as_ref()
            {
                let intrinsic = f64::from(self.children[slot].max_intrinsic_width(self.height));
                if intrinsic.is_finite() && intrinsic > 0.0 {
                    self.intrinsic_measurements.push(ColumnMeasurement {
                        key: key.clone(),
                        index: record.global,
                        extent: intrinsic,
                    });
                }
            }
        }
    }

    fn draw_sort_indicator(&self, ctx: &mut RenderContext, bounds: Rect, direction: SortDirection) {
        const GLYPH: f32 = 7.0;
        const PAD: f32 = 6.0;
        let center_x = bounds.right() - PAD - GLYPH / 2.0;
        let center_y = bounds.top() + bounds.height() / 2.0;
        let half = GLYPH / 2.0;
        for row in 0..4 {
            let t = row as f32 / 3.0;
            let bar_half = match direction {
                SortDirection::Ascending => half * t,
                SortDirection::Descending => half * (1.0 - t),
            };
            ctx.draw_rect(
                Rect::from_xywh(
                    center_x - bar_half,
                    center_y - half + row as f32 * (GLYPH / 4.0),
                    (bar_half * 2.0).max(1.0),
                    (GLYPH / 4.0).max(1.0),
                ),
                &BoxStyle::new().fill(self.style.sort_indicator_color()),
            );
        }
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Element
    for HeaderElement<CellInput, ColumnKey>
{
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.needs_reconcile {
            let mut build_context = self.layout_build_context(ctx.environment());
            build_context.set_runtime_context(ctx.runtime_context().cloned().or_else(|| {
                self.mount_ctx
                    .as_ref()
                    .map(|mount| mount.runtime_context().clone())
            }));
            if let Err(error) = self.reconcile(&mut build_context) {
                self.last_error = Some(error);
            }
        }
        self.refresh_bounds_and_measurements(ctx);
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            checked_local_f32(
                self.viewport
                    .as_ref()
                    .map_or(0.0, |viewport| viewport.viewport_extent),
            )
            .unwrap_or(f32::MAX)
        };
        let height = if constraints.has_bounded_height() {
            constraints.max.height.min(self.height)
        } else {
            self.height
        };
        constraints.constrain(Size::new(width, height))
    }

    fn sized_by_parent(&self) -> bool {
        true
    }

    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            checked_local_f32(
                self.viewport
                    .as_ref()
                    .map_or(0.0, |viewport| viewport.viewport_extent),
            )
            .unwrap_or(f32::MAX)
        };
        let height = if constraints.has_bounded_height() {
            constraints.max.height.min(self.height)
        } else {
            self.height
        };
        constraints.constrain(Size::new(width, height))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if !self.style.header_background_color().is_transparent() {
            ctx.draw_rect(
                Rect::from_xywh(0.0, 0.0, size.width, size.height),
                &BoxStyle::new().fill(self.style.header_background_color()),
            );
        }
        ctx.push_clip(Rect::from_xywh(0.0, 0.0, size.width, size.height));
        for ((child, bounds), record) in self
            .children
            .iter()
            .zip(self.child_bounds.iter())
            .zip(self.slots.iter())
        {
            ctx.push_transform(Transform2D::from_translation(bounds.origin));
            child.render_culled(ctx, bounds.size);
            ctx.pop_transform();
            if let Some(key) = record.key.as_ref()
                && let Some(direction) = self.frame.committed_sort.direction_for(key)
            {
                self.draw_sort_indicator(ctx, *bounds, direction);
            }
        }
        if let Some(x) = self.drop_indicator_x {
            ctx.draw_rect(
                Rect::from_xywh(x - 1.0, 0.0, 2.0, size.height),
                &BoxStyle::new().fill(self.style.sort_indicator_color()),
            );
        }
        ctx.pop_clip();
        if self.style.header_border_extent() > 0.0
            && !self.style.header_border_color().is_transparent()
        {
            let y = (size.height - self.style.header_border_extent()).max(0.0);
            ctx.draw_rect(
                Rect::from_xywh(0.0, y, size.width, self.style.header_border_extent()),
                &BoxStyle::new().fill(self.style.header_border_color()),
            );
        }
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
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
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn clips_content(&self) -> bool {
        true
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Lifecycle
    for HeaderElement<CellInput, ColumnKey>
{
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.mount_ctx = None;
        self.pinned.clear();
    }
}

impl<CellInput: Send + Sync + 'static, ColumnKey: TableKey> Accessible
    for HeaderElement<CellInput, ColumnKey>
{
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(AccessibilityRole::Row)
                .element_id(self.id)
                .name("Column headers"),
        )
    }
}

fn resolve_header<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    global: TableIndex,
) -> ResolvedHeader<CellInput, ColumnKey> {
    let key = snapshot.column_key(global);
    let descriptor = snapshot.descriptor(global);
    match (key, descriptor) {
        (TableLoadState::Ready(key), TableLoadState::Ready(descriptor))
            if descriptor.key() == &key =>
        {
            ResolvedHeader::Loaded {
                key,
                descriptor,
                actionable: true,
            }
        }
        (TableLoadState::Ready(key), TableLoadState::Stale(descriptor))
            if descriptor.key() == &key =>
        {
            ResolvedHeader::Loaded {
                key,
                descriptor,
                actionable: false,
            }
        }
        (TableLoadState::Error(error), _) | (_, TableLoadState::Error(error)) => {
            ResolvedHeader::Placeholder(HeaderPlaceholderKind::Error(error))
        }
        (TableLoadState::Loading, _) | (_, TableLoadState::Loading) => {
            ResolvedHeader::Placeholder(HeaderPlaceholderKind::Loading)
        }
        (TableLoadState::Stale(_), _) => ResolvedHeader::Placeholder(HeaderPlaceholderKind::Stale),
        (TableLoadState::Empty, TableLoadState::Empty) => {
            ResolvedHeader::Placeholder(HeaderPlaceholderKind::Empty)
        }
        _ => ResolvedHeader::Placeholder(HeaderPlaceholderKind::Invalid(
            HeaderInvalidReason::MismatchedDescriptor,
        )),
    }
}

fn placeholder_identity_kind(kind: &HeaderPlaceholderKind) -> HeaderPlaceholderIdentityKind {
    match kind {
        HeaderPlaceholderKind::Loading => HeaderPlaceholderIdentityKind::Loading,
        HeaderPlaceholderKind::Stale => HeaderPlaceholderIdentityKind::Stale,
        HeaderPlaceholderKind::Empty => HeaderPlaceholderIdentityKind::Empty,
        HeaderPlaceholderKind::Error(_) => HeaderPlaceholderIdentityKind::Error,
        HeaderPlaceholderKind::Invalid(_) => HeaderPlaceholderIdentityKind::Invalid,
    }
}

fn slot_record<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    desired: &DesiredHeader<CellInput, ColumnKey>,
) -> HeaderSlotRecord<ColumnKey> {
    match &desired.resolved {
        ResolvedHeader::Loaded {
            key,
            descriptor,
            actionable,
        } => HeaderSlotRecord {
            global: desired.global,
            local: desired.local,
            identity: desired.identity.clone(),
            key: Some(key.clone()),
            actionable: *actionable,
            capabilities: descriptor.capabilities(),
            intrinsic: matches!(descriptor.width().kind(), ColumnWidthKind::Intrinsic { .. }),
        },
        ResolvedHeader::Placeholder(_) => HeaderSlotRecord {
            global: desired.global,
            local: desired.local,
            identity: desired.identity.clone(),
            key: None,
            actionable: false,
            capabilities: ColumnCapabilities::default(),
            intrinsic: false,
        },
    }
}

fn build_header_view<CellInput: Send + Sync + 'static, ColumnKey: TableKey>(
    frame: &HeaderFrame<CellInput, ColumnKey>,
    desired: &DesiredHeader<CellInput, ColumnKey>,
) -> Box<dyn AnyView> {
    let global = desired.global;
    match &desired.resolved {
        ResolvedHeader::Loaded {
            key,
            descriptor,
            actionable,
        } => {
            let content = descriptor.build_header(crate::source::TableHeaderBuildContext {
                key,
                display_column: global,
                committed_sort: frame.committed_sort.as_ref(),
            });
            let capabilities = descriptor.capabilities();
            let sort = frame
                .committed_sort
                .direction_for(key)
                .map(accessibility_sort_direction);
            let capability_value = header_capability_value(capabilities);
            let behavior = frame.accessibility.as_ref().map(|coordinator| {
                SemanticBehavior::new(HeaderSemanticBehavior {
                    coordinator: coordinator.clone(),
                    key: key.clone(),
                    column: global,
                    capabilities,
                    actionable: *actionable,
                })
            });
            Box::new(TableCellView::new(
                content,
                TableCellSemantics {
                    role: AccessibilityRole::ColumnHeader,
                    row: TableIndex::ZERO,
                    column: global,
                    label: descriptor.shared_accessible_label(),
                    value: descriptor.shared_accessible_label(),
                    sort,
                    capability_value,
                    behavior,
                },
            ))
        }
        ResolvedHeader::Placeholder(kind) => {
            let content = (frame.placeholder)(HeaderPlaceholderContext {
                global_column: global,
                local_column: desired.local,
                kind,
            });
            let state = header_placeholder_label(kind);
            Box::new(TableCellView::new(
                content,
                TableCellSemantics {
                    role: AccessibilityRole::ColumnHeader,
                    row: TableIndex::ZERO,
                    column: global,
                    label: Arc::clone(&state),
                    value: state,
                    sort: None,
                    capability_value: None,
                    behavior: None,
                },
            ))
        }
    }
}

fn accessibility_sort_direction(direction: SortDirection) -> AccessibilitySortDirection {
    match direction {
        SortDirection::Ascending => AccessibilitySortDirection::Ascending,
        SortDirection::Descending => AccessibilitySortDirection::Descending,
    }
}

fn header_capability_value(capabilities: ColumnCapabilities) -> Option<Arc<str>> {
    match (
        capabilities.resize_bounds.is_some(),
        capabilities.reorderable,
    ) {
        (true, true) => Some(Arc::from("Resizable, reorderable")),
        (true, false) => Some(Arc::from("Resizable")),
        (false, true) => Some(Arc::from("Reorderable")),
        (false, false) => None,
    }
}

fn header_placeholder_label(kind: &HeaderPlaceholderKind) -> Arc<str> {
    match kind {
        HeaderPlaceholderKind::Loading => Arc::from("Loading column"),
        HeaderPlaceholderKind::Stale => Arc::from("Stale column"),
        HeaderPlaceholderKind::Empty => Arc::from("Empty column"),
        HeaderPlaceholderKind::Error(error) => Arc::clone(&error.message),
        HeaderPlaceholderKind::Invalid(HeaderInvalidReason::MismatchedDescriptor) => {
            Arc::from("Invalid column")
        }
        HeaderPlaceholderKind::Invalid(HeaderInvalidReason::DuplicateReadyKey { .. }) => {
            Arc::from("Duplicate column")
        }
    }
}

fn validate_viewport(
    viewport: &PreparedAxisViewport,
    segment: ColumnSegmentMap,
) -> Result<(), TableDataError> {
    if viewport.metrics.count() != segment.count() {
        return Err(TableDataError::invalid(
            "header viewport metrics do not match the column segment",
        ));
    }
    if !viewport.viewport_extent.is_finite() || viewport.viewport_extent < 0.0 {
        return Err(TableDataError::invalid(
            "header viewport extent must be finite and nonnegative",
        ));
    }
    if viewport.position.leading() > viewport.metrics.count() {
        return Err(TableDataError::invalid(
            "header viewport position exceeds the segment",
        ));
    }
    validate_window_range(viewport.window.visible, viewport.metrics.count())?;
    validate_window_range(viewport.window.overscan, viewport.metrics.count())?;
    validate_window_range(viewport.window.predicted, viewport.metrics.count())?;
    if !range_contains(viewport.window.overscan, viewport.window.visible)
        || !range_contains(viewport.window.predicted, viewport.window.overscan)
    {
        return Err(TableDataError::invalid(
            "header viewport tiers must be nested",
        ));
    }
    Ok(())
}

fn validate_window_range(range: AxisRange, count: TableIndex) -> Result<(), TableDataError> {
    if range.end_exclusive() > count {
        return Err(TableDataError::invalid(
            "header viewport range exceeds the segment",
        ));
    }
    Ok(())
}

fn range_contains(outer: AxisRange, inner: AxisRange) -> bool {
    outer.start() <= inner.start() && inner.end_exclusive() <= outer.end_exclusive()
}

fn header_geometry_error(error: AxisGeometryError) -> TableDataError {
    TableDataError::new(
        TableErrorKind::InvalidSource,
        format!("invalid header geometry: {error}"),
    )
}

fn checked_local_f32(value: f64) -> Option<f32> {
    (value.is_finite() && value >= f64::from(f32::MIN) && value <= f64::from(f32::MAX))
        .then_some(value as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn stale_column_keys_are_structural_placeholders_not_ready_identities() {
        let projected = HeaderProjectedColumn::<String, u64>::from_states(
            TableLoadState::Stale(7),
            TableLoadState::Empty,
        );
        assert!(matches!(
            projected,
            HeaderProjectedColumn::Placeholder(HeaderPlaceholderKind::Stale)
        ));
    }

    use kui::component::primitives::TextView;
    use kui::composites::{AxisExtents, AxisPosition, AxisWindowRequest, calculate_axis_window};
    use kui::environment::Environment;

    use crate::source::{
        ColumnResizeBounds, ColumnWidth, CommittedSort, SortDescriptor, SortDirection,
        SyntheticTableColumnSource,
    };

    #[derive(Clone, Debug)]
    struct CountedSortKey {
        value: u64,
        hashes: Arc<AtomicUsize>,
        equalities: Arc<AtomicUsize>,
    }

    impl PartialEq for CountedSortKey {
        fn eq(&self, other: &Self) -> bool {
            self.equalities.fetch_add(1, Ordering::Relaxed);
            self.value == other.value
        }
    }

    impl Eq for CountedSortKey {}

    impl Hash for CountedSortKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.hashes.fetch_add(1, Ordering::Relaxed);
            self.value.hash(state);
        }
    }

    fn counted_key(
        value: u64,
        hashes: &Arc<AtomicUsize>,
        equalities: &Arc<AtomicUsize>,
    ) -> CountedSortKey {
        CountedSortKey {
            value,
            hashes: Arc::clone(hashes),
            equalities: Arc::clone(equalities),
        }
    }

    fn descriptor(index: TableIndex) -> TableColumnDescriptor<String, u64> {
        keyed_descriptor(index.get())
    }

    fn keyed_descriptor(key: u64) -> TableColumnDescriptor<String, u64> {
        TableColumnDescriptor::text(
            key,
            format!("Column {key}"),
            ColumnWidth::fixed(40.0).unwrap(),
            ColumnCapabilities {
                sortable: true,
                resize_bounds: Some(ColumnResizeBounds::new(24.0, None).unwrap()),
                reorderable: true,
                row_header: false,
            },
        )
    }

    fn prepared(
        metrics: &kui::composites::AxisExtentSnapshot,
        start: u64,
        viewport_extent: f64,
    ) -> PreparedAxisViewport {
        let position = AxisPosition::new(TableIndex::new(start), 0.0).unwrap();
        let window = calculate_axis_window(
            metrics,
            AxisWindowRequest {
                position,
                viewport_extent,
                overscan_before: 40.0,
                overscan_after: 40.0,
                predicted_before: 40.0,
                predicted_after: 40.0,
            },
        )
        .unwrap();
        PreparedAxisViewport {
            metrics: metrics.clone(),
            position,
            viewport_extent,
            window,
        }
    }

    fn build_context() -> BuildContext<'static> {
        BuildContext::new(Box::leak(Box::new(Environment::new())))
    }

    #[test]
    fn billion_column_header_realization_is_viewport_bounded() {
        let source = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(1_000_000_000),
            ColumnWidth::fixed(40.0).unwrap(),
            descriptor,
        )
        .unwrap();
        let snapshot = source.snapshot();
        let metrics = snapshot.metrics();
        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(snapshot, CommittedSort::default(), DataRevisions::default()),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 1_000_000_000).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header
            .set_viewport(prepared(&metrics, 900_000_000, 160.0))
            .unwrap();
        header.reconcile(&mut context).unwrap();

        let diagnostics = header.diagnostics_snapshot();
        assert!(diagnostics.realized <= 10, "{diagnostics:?}");
        assert!(diagnostics.last_candidates <= 10, "{diagnostics:?}");
        assert_eq!(header.children.len(), header.slots.len());
        assert_eq!(header.local_to_slot.len(), header.slots.len());
    }

    #[test]
    fn hundred_thousand_committed_sorts_do_work_only_for_realized_headers() {
        let hashes = Arc::new(AtomicUsize::new(0));
        let equalities = Arc::new(AtomicUsize::new(0));
        let source_hashes = Arc::clone(&hashes);
        let source_equalities = Arc::clone(&equalities);
        let source = SyntheticTableColumnSource::<String, CountedSortKey>::new(
            TableIndex::new(100_000),
            ColumnWidth::fixed(40.0).unwrap(),
            move |index| {
                let key = counted_key(index.get(), &source_hashes, &source_equalities);
                TableColumnDescriptor::text(
                    key,
                    format!("Column {}", index.get()),
                    ColumnWidth::fixed(40.0).unwrap(),
                    ColumnCapabilities::default(),
                )
            },
        )
        .unwrap();
        let snapshot = source.snapshot();
        let metrics = snapshot.metrics();
        let descriptors: Arc<[SortDescriptor<CountedSortKey>]> = (0..100_000)
            .map(|value| SortDescriptor {
                column: counted_key(value, &hashes, &equalities),
                direction: SortDirection::Ascending,
            })
            .collect::<Vec<_>>()
            .into();
        let committed = CommittedSort::new(descriptors).unwrap();
        hashes.store(0, Ordering::Relaxed);
        equalities.store(0, Ordering::Relaxed);

        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(
                snapshot.clone(),
                committed.clone(),
                DataRevisions::default(),
            ),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 100_000).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header
            .set_viewport(prepared(&metrics, 50_000, 160.0))
            .unwrap();
        header.reconcile(&mut context).unwrap();
        let realized = header.slots.len();
        assert!(realized <= 10);
        assert!(
            hashes.load(Ordering::Relaxed) <= realized * 16,
            "header construction/reconcile must not hash the 100k committed-sort domain: hashes={}, realized={realized}",
            hashes.load(Ordering::Relaxed),
        );

        let equivalent = CommittedSort::new(committed.descriptors_arc()).unwrap();
        hashes.store(0, Ordering::Relaxed);
        equalities.store(0, Ordering::Relaxed);
        header.set_frame(
            HeaderFrame::new(snapshot, equivalent, DataRevisions::default()),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 100_000).unwrap()),
        );
        assert_eq!(hashes.load(Ordering::Relaxed), 0);
        assert_eq!(equalities.load(Ordering::Relaxed), 0);

        let before = hashes.load(Ordering::Relaxed);
        for record in &header.slots {
            if let Some(key) = record.key.as_ref() {
                let _ = header.frame.committed_sort.direction_for(key);
            }
        }
        assert_eq!(hashes.load(Ordering::Relaxed) - before, realized);
    }

    #[test]
    fn zero_viewport_retains_nodes_but_true_zero_tears_them_down() {
        let source = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(20),
            ColumnWidth::fixed(40.0).unwrap(),
            descriptor,
        )
        .unwrap();
        let snapshot = source.snapshot();
        let metrics = snapshot.metrics();
        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(snapshot, CommittedSort::default(), DataRevisions::default()),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 20).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header.set_viewport(prepared(&metrics, 0, 120.0)).unwrap();
        header.reconcile(&mut context).unwrap();
        let retained = header.children.len();
        let first_id = header.children[0].element_id();

        header.set_viewport(prepared(&metrics, 0, 0.0)).unwrap();
        header.reconcile(&mut context).unwrap();
        assert_eq!(header.children.len(), retained);
        assert_eq!(header.children[0].element_id(), first_id);
        for (slot, bounds) in header.child_bounds.iter_mut().enumerate() {
            *bounds = Rect::from_xywh(slot as f32 * 40.0, 0.0, 40.0, 28.0);
        }
        assert!(header.hit_candidate_at(Point::new(20.0, 14.0)).is_none());
        assert!(
            Accessible::accessibility_virtual_children(
                &header,
                Rect::from_xywh(0.0, 0.0, 120.0, 28.0),
            )
            .is_empty()
        );

        let empty = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::ZERO,
            ColumnWidth::fixed(40.0).unwrap(),
            descriptor,
        )
        .unwrap();
        let empty_snapshot = empty.snapshot();
        header.set_frame(
            HeaderFrame::new(
                empty_snapshot.clone(),
                CommittedSort::default(),
                DataRevisions::default(),
            ),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 0).unwrap()),
        );
        header
            .set_viewport(prepared(&empty_snapshot.metrics(), 0, 0.0))
            .unwrap();
        header.reconcile(&mut context).unwrap();
        assert!(header.children.is_empty());
    }

    #[test]
    fn typed_hits_and_non_child_drop_indicator_stay_retained_bounded() {
        let source = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(4),
            ColumnWidth::fixed(40.0).unwrap(),
            descriptor,
        )
        .unwrap();
        let snapshot = source.snapshot();
        let metrics = snapshot.metrics();
        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(snapshot, CommittedSort::default(), DataRevisions::default())
                .with_placeholder_builder(|_| Box::new(TextView::new("placeholder"))),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 4).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header.set_viewport(prepared(&metrics, 0, 160.0)).unwrap();
        header.reconcile(&mut context).unwrap();
        for (slot, bounds) in header.child_bounds.iter_mut().enumerate() {
            *bounds = Rect::from_xywh(slot as f32 * 40.0, 0.0, 40.0, 28.0);
        }
        header.slots[1].capabilities.resize_bounds =
            Some(ColumnResizeBounds::new(24.0, None).unwrap());
        header.pin_key(1, HeaderPinOwner::Interaction);
        header.pin_key(1, HeaderPinOwner::ActiveCell);
        assert!(header.is_pinned(&1));
        assert!(header.is_pinned_by(&1, HeaderPinOwner::Interaction));
        assert!(header.is_pinned_by(&1, HeaderPinOwner::ActiveCell));
        let hit = header
            .hit_candidate_at(Point::new(79.0, 14.0))
            .expect("ready header hit");
        assert_eq!(hit.key, 1);
        assert_eq!(hit.global_column, TableIndex::new(1));
        assert!(hit.grip.is_some());
        let children = header.children.len();
        header.set_drop_indicator(Some(80.0));
        assert_eq!(header.children.len(), children);
        header.unpin_key(&1, HeaderPinOwner::Interaction);
        assert!(header.is_pinned(&1));
        assert!(!header.is_pinned_by(&1, HeaderPinOwner::Interaction));
        assert!(header.is_pinned_by(&1, HeaderPinOwner::ActiveCell));
        header.unpin_key(&1, HeaderPinOwner::ActiveCell);
        header.clear_pins();
        assert!(!header.is_pinned(&1));
        assert!(header.take_error().is_none());
        assert!(header.take_intrinsic_measurements().is_empty());
    }

    #[test]
    fn malformed_viewport_is_rejected_without_replacing_the_previous_one() {
        let source = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(5),
            ColumnWidth::fixed(40.0).unwrap(),
            descriptor,
        )
        .unwrap();
        let snapshot = source.snapshot();
        let metrics = snapshot.metrics();
        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(snapshot, CommittedSort::default(), DataRevisions::default()),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 5).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header.set_viewport(prepared(&metrics, 0, 80.0)).unwrap();
        header.reconcile(&mut context).unwrap();
        let previous = header.viewport.as_ref().unwrap().window;
        let wrong_metrics = AxisExtents::uniform(TableIndex::new(4), 40.0)
            .unwrap()
            .snapshot();
        assert!(
            header
                .set_viewport(prepared(&wrong_metrics, 0, 80.0))
                .is_err()
        );
        assert_eq!(header.viewport.as_ref().unwrap().window, previous);
    }

    #[test]
    fn same_revision_sibling_snapshot_moves_stable_key_without_replacing_its_node() {
        let first_keys: Arc<[u64]> = Arc::from([10_u64, 20, 30, 40]);
        let first_projection = Arc::clone(&first_keys);
        let first = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(4),
            ColumnWidth::fixed(40.0).unwrap(),
            move |index| keyed_descriptor(first_projection[index.get() as usize]),
        )
        .unwrap();
        let first_snapshot = first.snapshot();
        let first_metrics = first_snapshot.metrics();
        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(
                first_snapshot,
                CommittedSort::default(),
                DataRevisions::default(),
            ),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 4).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header
            .set_viewport(prepared(&first_metrics, 0, 160.0))
            .unwrap();
        header.reconcile(&mut context).unwrap();
        let original_slot = header
            .identity_to_slot
            .get(&HeaderIdentity::Ready(20))
            .copied()
            .unwrap();
        let original_id = header.children[original_slot].element_id();

        let next_keys: Arc<[u64]> = Arc::from([30_u64, 10, 20, 40]);
        let next_projection = Arc::clone(&next_keys);
        let next = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(4),
            ColumnWidth::fixed(40.0).unwrap(),
            move |index| keyed_descriptor(next_projection[index.get() as usize]),
        )
        .unwrap();
        let next_snapshot = next.snapshot();
        let next_metrics = next_snapshot.metrics();
        header.set_frame(
            HeaderFrame::new(
                next_snapshot,
                CommittedSort::default(),
                DataRevisions::default(),
            ),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 4).unwrap()),
        );
        header
            .set_viewport(prepared(&next_metrics, 0, 160.0))
            .unwrap();
        header.reconcile(&mut context).unwrap();

        let moved_slot = header
            .identity_to_slot
            .get(&HeaderIdentity::Ready(20))
            .copied()
            .unwrap();
        assert_eq!(header.slots[moved_slot].global, TableIndex::new(2));
        assert_eq!(header.children[moved_slot].element_id(), original_id);
    }

    #[test]
    fn shared_projected_owners_reject_duplicate_crossing_frozen_boundary() {
        let source = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(4),
            ColumnWidth::fixed(40.0).unwrap(),
            |index| {
                keyed_descriptor(if matches!(index.get(), 0 | 2) {
                    7
                } else {
                    index.get()
                })
            },
        )
        .unwrap();
        let snapshot = source.snapshot();
        let owners = Arc::new(HeaderReadyKeyOwners::from_projected([
            (7, TableIndex::new(0)),
            (1, TableIndex::new(1)),
            (7, TableIndex::new(2)),
            (3, TableIndex::new(3)),
        ]));
        let segment_metrics = AxisExtents::uniform(TableIndex::new(2), 40.0)
            .unwrap()
            .snapshot();
        let mut context = build_context();
        let mut frozen = HeaderElement::new(
            HeaderFrame::new(
                snapshot.clone(),
                CommittedSort::default(),
                DataRevisions::default(),
            )
            .with_ready_key_owners(Arc::clone(&owners)),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 2).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        let mut scrolling = HeaderElement::new(
            HeaderFrame::new(snapshot, CommittedSort::default(), DataRevisions::default())
                .with_ready_key_owners(owners),
            ColumnSegmentMap::new(AxisRange::from_u64(2, 4).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        frozen
            .set_viewport(prepared(&segment_metrics, 0, 80.0))
            .unwrap();
        scrolling
            .set_viewport(prepared(&segment_metrics, 0, 80.0))
            .unwrap();
        frozen.reconcile(&mut context).unwrap();
        scrolling.reconcile(&mut context).unwrap();

        assert!(
            frozen
                .identity_to_slot
                .contains_key(&HeaderIdentity::Ready(7))
        );
        assert!(
            !scrolling
                .identity_to_slot
                .contains_key(&HeaderIdentity::Ready(7))
        );
        assert_eq!(scrolling.diagnostics_snapshot().duplicate_ready_keys, 1);
    }

    #[test]
    fn pinned_out_of_window_coordinate_participates_in_global_duplicate_ownership() {
        let source = SyntheticTableColumnSource::<String, u64>::new(
            TableIndex::new(100),
            ColumnWidth::fixed(40.0).unwrap(),
            |index| {
                keyed_descriptor(if matches!(index.get(), 0 | 90) {
                    7
                } else {
                    index.get()
                })
            },
        )
        .unwrap();
        let snapshot = source.snapshot();
        let metrics = snapshot.metrics();
        let mut context = build_context();
        let mut header = HeaderElement::new(
            HeaderFrame::new(
                snapshot.clone(),
                CommittedSort::default(),
                DataRevisions::default(),
            ),
            ColumnSegmentMap::new(AxisRange::from_u64(0, 100).unwrap()),
            28.0,
            TableStyle::default(),
            &context,
        )
        .unwrap();
        header.set_viewport(prepared(&metrics, 0, 40.0)).unwrap();
        header.reconcile(&mut context).unwrap();
        header.pin_key(7, HeaderPinOwner::Interaction);

        let mut owners = HeaderReadyKeyOwners::from_projected([(7, TableIndex::new(90))]);
        header.append_pinned_ready_key_owners(snapshot.as_ref(), &mut owners);

        assert_eq!(owners.first(&7), Some(TableIndex::ZERO));
    }

    #[test]
    fn placeholder_identity_ignores_content_and_metrics_but_tracks_column_structure() {
        let base = HeaderCoordinateRevisionStamp::from(ColumnRevisions {
            content: 1,
            order: 2,
            schema: 3,
            metrics: 4,
        });
        assert_eq!(
            base,
            HeaderCoordinateRevisionStamp::from(ColumnRevisions {
                content: 5,
                order: 2,
                schema: 3,
                metrics: 99,
            }),
            "content-only and metric-only publications preserve coordinate identity",
        );
        for changed in [
            ColumnRevisions {
                content: 1,
                order: 5,
                schema: 3,
                metrics: 4,
            },
            ColumnRevisions {
                content: 1,
                order: 2,
                schema: 5,
                metrics: 4,
            },
        ] {
            assert_ne!(base, HeaderCoordinateRevisionStamp::from(changed));
        }
    }

    #[test]
    fn placeholder_identity_tracks_data_ordering_and_universe_not_data_content() {
        let columns = ColumnRevisions {
            content: 11,
            order: 12,
            schema: 13,
            metrics: 14,
        };
        let base = HeaderCoordinateRevisionStamp::from_revisions(
            DataRevisions {
                content: 1,
                ordering: 2,
                universe: 3,
            },
            columns,
        );
        assert_eq!(
            base,
            HeaderCoordinateRevisionStamp::from_revisions(
                DataRevisions {
                    content: 99,
                    ordering: 2,
                    universe: 3,
                },
                columns,
            ),
        );
        for data in [
            DataRevisions {
                content: 1,
                ordering: 9,
                universe: 3,
            },
            DataRevisions {
                content: 1,
                ordering: 2,
                universe: 9,
            },
        ] {
            assert_ne!(
                base,
                HeaderCoordinateRevisionStamp::from_revisions(data, columns),
            );
        }
    }
}
