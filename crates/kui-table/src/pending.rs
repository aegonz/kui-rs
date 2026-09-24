#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use kui::DirtyRegistry;
use kui::TableIndex;
use kui::component::DirtyKind;
use kui::interaction::ElementId;
use parking_lot::Mutex;
use smallvec::SmallVec;

use crate::selection::{SelectionChange, SelectionChangeKind};
use crate::source::{
    ChangedColumns, ColumnChangeKind, ColumnChangeSet, ColumnMetricDamage, DataChangeKind,
    DataChangeSet, TableDataError, TableKey,
};

const MAX_DETAILS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EnqueueOutcome {
    Accepted,
    OverflowReset,
    StaleRoute,
    StaleSequence,
}

impl EnqueueOutcome {
    const fn accepted(self) -> bool {
        matches!(self, Self::Accepted | Self::OverflowReset)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RoutedPending<Change> {
    epoch: u64,
    change: Change,
}

impl<Change> RoutedPending<Change> {
    pub(crate) const fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) const fn change(&self) -> &Change {
        &self.change
    }

    pub(crate) fn into_change(self) -> Change {
        self.change
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingErrorDomain {
    Data,
    Columns,
}

struct PendingPresentationError {
    domain: PendingErrorDomain,
    epoch: u64,
    error: TableDataError,
}

struct Domain<Change> {
    next_epoch: u64,
    active_epoch: u64,
    exhausted: bool,
    pending: Option<RoutedPending<Change>>,
}

impl<Change> Default for Domain<Change> {
    fn default() -> Self {
        Self {
            next_epoch: 0,
            active_epoch: 0,
            exhausted: false,
            pending: None,
        }
    }
}

impl<Change> Domain<Change> {
    fn activate(&mut self, label: &str) -> Result<u64, TableDataError> {
        if self.exhausted {
            return Err(TableDataError::invalid(format!(
                "{label} callback route epoch exhausted"
            )));
        }
        let Some(epoch) = self.next_epoch.checked_add(1) else {
            self.exhausted = true;
            self.active_epoch = 0;
            self.pending = None;
            return Err(TableDataError::invalid(format!(
                "{label} callback route epoch exhausted"
            )));
        };
        if epoch == 0 {
            return Err(TableDataError::invalid(format!(
                "{label} callback route epoch wrapped to zero"
            )));
        }
        self.next_epoch = epoch;
        self.active_epoch = epoch;
        self.pending = None;
        Ok(epoch)
    }

    fn invalidate(&mut self, epoch: u64) -> bool {
        if epoch == 0 || self.active_epoch != epoch {
            return false;
        }
        self.active_epoch = 0;
        self.pending = None;
        true
    }

    #[cfg(test)]
    fn clear(&mut self, epoch: u64) -> bool {
        if epoch == 0 || self.active_epoch != epoch {
            return false;
        }
        self.pending = None;
        true
    }

    fn drain(&mut self) -> Option<RoutedPending<Change>> {
        let pending = self.pending.take()?;
        (pending.epoch == self.active_epoch && self.active_epoch != 0).then_some(pending)
    }
}

/// Three independently routed, bounded latest-change domains for one mounted
/// Table. Route epoch validation, coalescing, and attributed wake-up all occur
/// while holding the matching domain lock, closing callback/unmount races.
pub(crate) struct PendingTableChanges<ColumnKey: TableKey, RowKey: TableKey> {
    data: Mutex<Domain<DataChangeSet<ColumnKey>>>,
    columns: Mutex<Domain<ColumnChangeSet<ColumnKey>>>,
    selection: Mutex<Domain<SelectionChange<RowKey>>>,
    error: Mutex<Option<PendingPresentationError>>,
    retired: AtomicBool,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    overflow_resets: AtomicU64,
    #[cfg(test)]
    before_wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl<ColumnKey: TableKey, RowKey: TableKey> Default for PendingTableChanges<ColumnKey, RowKey> {
    fn default() -> Self {
        Self::new()
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> PendingTableChanges<ColumnKey, RowKey> {
    pub(crate) fn new() -> Self {
        Self {
            data: Mutex::new(Domain::default()),
            columns: Mutex::new(Domain::default()),
            selection: Mutex::new(Domain::default()),
            error: Mutex::new(None),
            retired: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            overflow_resets: AtomicU64::new(0),
            #[cfg(test)]
            before_wake: Mutex::new(None),
        }
    }

    pub(crate) fn activate_data(
        self: &Arc<Self>,
        registry: Weak<DirtyRegistry>,
        table_id: ElementId,
    ) -> Result<DataPendingRoute<ColumnKey, RowKey>, TableDataError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(TableDataError::invalid("table callback routes are retired"));
        }
        let mut domain = self.data.lock();
        if self.retired.load(Ordering::Acquire) {
            return Err(TableDataError::invalid("table callback routes are retired"));
        }
        let previous_epoch = domain.active_epoch;
        let activated = domain.activate("data");
        self.clear_error_for(PendingErrorDomain::Data, previous_epoch);
        let epoch = activated?;
        Ok(DataPendingRoute {
            pending: Arc::clone(self),
            epoch,
            registry,
            table_id,
        })
    }

    pub(crate) fn activate_columns(
        self: &Arc<Self>,
        registry: Weak<DirtyRegistry>,
        table_id: ElementId,
    ) -> Result<ColumnPendingRoute<ColumnKey, RowKey>, TableDataError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(TableDataError::invalid("table callback routes are retired"));
        }
        let mut domain = self.columns.lock();
        if self.retired.load(Ordering::Acquire) {
            return Err(TableDataError::invalid("table callback routes are retired"));
        }
        let previous_epoch = domain.active_epoch;
        let activated = domain.activate("column");
        self.clear_error_for(PendingErrorDomain::Columns, previous_epoch);
        let epoch = activated?;
        Ok(ColumnPendingRoute {
            pending: Arc::clone(self),
            epoch,
            registry,
            table_id,
        })
    }

    #[cfg(test)]
    pub(crate) fn activate_selection(
        self: &Arc<Self>,
        registry: Weak<DirtyRegistry>,
        table_id: ElementId,
    ) -> Result<SelectionPendingRoute<ColumnKey, RowKey>, TableDataError> {
        self.activate_selection_with_known_active(registry, table_id, Arc::new(Mutex::new(None)))
    }

    pub(crate) fn activate_selection_with_known_active(
        self: &Arc<Self>,
        registry: Weak<DirtyRegistry>,
        table_id: ElementId,
        known_active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>,
    ) -> Result<SelectionPendingRoute<ColumnKey, RowKey>, TableDataError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(TableDataError::invalid("table callback routes are retired"));
        }
        let mut domain = self.selection.lock();
        if self.retired.load(Ordering::Acquire) {
            return Err(TableDataError::invalid("table callback routes are retired"));
        }
        let epoch = domain.activate("selection")?;
        Ok(SelectionPendingRoute {
            pending: Arc::clone(self),
            epoch,
            registry,
            table_id,
            known_active,
        })
    }

    pub(crate) fn invalidate_data(&self, epoch: u64) -> bool {
        let mut domain = self.data.lock();
        let invalidated = domain.invalidate(epoch);
        if invalidated {
            self.clear_error_for(PendingErrorDomain::Data, epoch);
        }
        invalidated
    }

    pub(crate) fn invalidate_columns(&self, epoch: u64) -> bool {
        let mut domain = self.columns.lock();
        let invalidated = domain.invalidate(epoch);
        if invalidated {
            self.clear_error_for(PendingErrorDomain::Columns, epoch);
        }
        invalidated
    }

    pub(crate) fn invalidate_selection(&self, epoch: u64) -> bool {
        self.selection.lock().invalidate(epoch)
    }

    #[cfg(test)]
    pub(crate) fn clear_data(&self, epoch: u64) -> bool {
        self.data.lock().clear(epoch)
    }

    #[cfg(test)]
    pub(crate) fn clear_columns(&self, epoch: u64) -> bool {
        self.columns.lock().clear(epoch)
    }

    #[cfg(test)]
    pub(crate) fn clear_selection(&self, epoch: u64) -> bool {
        self.selection.lock().clear(epoch)
    }

    pub(crate) fn drain_data(&self) -> Option<RoutedPending<DataChangeSet<ColumnKey>>> {
        self.data.lock().drain()
    }

    pub(crate) fn drain_columns(&self) -> Option<RoutedPending<ColumnChangeSet<ColumnKey>>> {
        self.columns.lock().drain()
    }

    pub(crate) fn drain_selection(&self) -> Option<RoutedPending<SelectionChange<RowKey>>> {
        self.selection.lock().drain()
    }

    pub(crate) fn drain_error(&self) -> Option<TableDataError> {
        // Global lock order is data -> columns -> selection -> error. Error
        // draining does not need selection state, so it takes the compatible
        // data -> columns -> error prefix and validates the routed slot before
        // returning it to the mounted UI model.
        let data = self.data.lock();
        let columns = self.columns.lock();
        let pending = self.error.lock().take()?;
        let active_epoch = match pending.domain {
            PendingErrorDomain::Data => data.active_epoch,
            PendingErrorDomain::Columns => columns.active_epoch,
        };
        (active_epoch != 0
            && active_epoch == pending.epoch
            && !self.retired.load(Ordering::Acquire))
        .then_some(pending.error)
    }

    pub(crate) fn active_data_epoch(&self) -> u64 {
        self.data.lock().active_epoch
    }

    pub(crate) fn active_column_epoch(&self) -> u64 {
        self.columns.lock().active_epoch
    }

    pub(crate) fn active_selection_epoch(&self) -> u64 {
        self.selection.lock().active_epoch
    }

    pub(crate) fn begin_mount(&self) -> Result<(), TableDataError> {
        let data = self.data.lock();
        let columns = self.columns.lock();
        let selection = self.selection.lock();
        if data.active_epoch != 0 || columns.active_epoch != 0 || selection.active_epoch != 0 {
            return Err(TableDataError::invalid(
                "cannot mount Table while callback routes remain active",
            ));
        }
        self.retired.store(false, Ordering::Release);
        Ok(())
    }

    pub(crate) fn retire_all(&self, data_epoch: u64, column_epoch: u64, selection_epoch: u64) {
        self.retired.store(true, Ordering::Release);
        // Keep the one global order explicit. Route callbacks take exactly one
        // owning domain and then `error`; retirement takes every domain in
        // declaration order and clears the bounded error slot last.
        let mut data = self.data.lock();
        let mut columns = self.columns.lock();
        let mut selection = self.selection.lock();
        let _ = data.invalidate(data_epoch);
        let _ = columns.invalidate(column_epoch);
        let _ = selection.invalidate(selection_epoch);
        *self.error.lock() = None;
        // `begin_mount` is UI-thread owned, but restoring the terminal value
        // here also makes an accidental concurrent mount/retire race end in
        // the conservative retired state.
        self.retired.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn overflow_resets(&self) -> u64 {
        self.overflow_resets.load(Ordering::Relaxed)
    }

    fn note_overflow_reset(&self) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.overflow_resets
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .expect("table inbox overflow diagnostic counter exhausted");
    }

    fn clear_error_for(&self, domain: PendingErrorDomain, epoch: u64) {
        if epoch == 0 {
            return;
        }
        let mut pending = self.error.lock();
        if pending
            .as_ref()
            .is_some_and(|pending| pending.domain == domain && pending.epoch == epoch)
        {
            *pending = None;
        }
    }

    fn enqueue_error_for<Change>(
        &self,
        domain: &Domain<Change>,
        route_domain: PendingErrorDomain,
        epoch: u64,
        error: TableDataError,
        registry: &Weak<DirtyRegistry>,
        table_id: ElementId,
    ) -> EnqueueOutcome {
        if epoch == 0 || domain.active_epoch != epoch || self.retired.load(Ordering::Acquire) {
            return EnqueueOutcome::StaleRoute;
        }
        *self.error.lock() = Some(PendingPresentationError {
            domain: route_domain,
            epoch,
            error,
        });
        #[cfg(test)]
        self.run_before_wake_hook();
        wake_layout_and_paint(registry, table_id);
        EnqueueOutcome::Accepted
    }

    #[cfg(test)]
    fn run_before_wake_hook(&self) {
        let hook = self.before_wake.lock().clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}

pub(crate) trait PendingRouteLifecycle {
    fn invalidate(&self);
}

/// Rollback ownership for one newly activated callback route.
///
/// Binding code commits only after the source snapshot, callback
/// subscription, and any companion lease have all been captured. Any error or
/// unwind before that point invalidates the exact activated epoch.
pub(crate) struct PendingRouteActivation<Route: PendingRouteLifecycle> {
    route: Option<Route>,
}

impl<Route: PendingRouteLifecycle> PendingRouteActivation<Route> {
    pub(crate) fn new(route: Route) -> Self {
        Self { route: Some(route) }
    }

    pub(crate) fn route(&self) -> &Route {
        self.route
            .as_ref()
            .expect("pending route activation is committed at most once")
    }

    pub(crate) fn commit(mut self) -> Route {
        self.route
            .take()
            .expect("pending route activation is committed at most once")
    }
}

impl<Route: PendingRouteLifecycle> Drop for PendingRouteActivation<Route> {
    fn drop(&mut self) {
        if let Some(route) = self.route.as_ref() {
            route.invalidate();
        }
    }
}

pub(crate) struct DataPendingRoute<ColumnKey: TableKey, RowKey: TableKey> {
    pending: Arc<PendingTableChanges<ColumnKey, RowKey>>,
    epoch: u64,
    registry: Weak<DirtyRegistry>,
    table_id: ElementId,
}

impl<ColumnKey: TableKey, RowKey: TableKey> Clone for DataPendingRoute<ColumnKey, RowKey> {
    fn clone(&self) -> Self {
        Self {
            pending: Arc::clone(&self.pending),
            epoch: self.epoch,
            registry: self.registry.clone(),
            table_id: self.table_id,
        }
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> DataPendingRoute<ColumnKey, RowKey> {
    pub(crate) const fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn enqueue(&self, change: DataChangeSet<ColumnKey>) -> EnqueueOutcome {
        let mut domain = self.pending.data.lock();
        let outcome = enqueue_data(&mut domain, self.epoch, change);
        if outcome.accepted() {
            if self.pending.retired.load(Ordering::Acquire) {
                domain.pending = None;
                return EnqueueOutcome::StaleRoute;
            }
            if outcome == EnqueueOutcome::OverflowReset {
                self.pending.note_overflow_reset();
            }
            #[cfg(test)]
            self.pending.run_before_wake_hook();
            wake_layout_and_paint(&self.registry, self.table_id);
        }
        outcome
    }

    pub(crate) fn enqueue_error(&self, error: TableDataError) -> EnqueueOutcome {
        let domain = self.pending.data.lock();
        self.pending.enqueue_error_for(
            &domain,
            PendingErrorDomain::Data,
            self.epoch,
            error,
            &self.registry,
            self.table_id,
        )
    }

    pub(crate) fn defer(&self, routed: RoutedPending<DataChangeSet<ColumnKey>>) -> EnqueueOutcome {
        if routed.epoch != self.epoch {
            return EnqueueOutcome::StaleRoute;
        }
        let mut domain = self.pending.data.lock();
        let outcome = defer_data(&mut domain, self.epoch, routed.change);
        if outcome.accepted() {
            if self.pending.retired.load(Ordering::Acquire) {
                domain.pending = None;
                return EnqueueOutcome::StaleRoute;
            }
            if outcome == EnqueueOutcome::OverflowReset {
                self.pending.note_overflow_reset();
            }
            #[cfg(test)]
            self.pending.run_before_wake_hook();
            wake_layout_and_paint(&self.registry, self.table_id);
        }
        outcome
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> PendingRouteLifecycle
    for DataPendingRoute<ColumnKey, RowKey>
{
    fn invalidate(&self) {
        let _ = self.pending.invalidate_data(self.epoch);
    }
}

pub(crate) struct ColumnPendingRoute<ColumnKey: TableKey, RowKey: TableKey> {
    pending: Arc<PendingTableChanges<ColumnKey, RowKey>>,
    epoch: u64,
    registry: Weak<DirtyRegistry>,
    table_id: ElementId,
}

impl<ColumnKey: TableKey, RowKey: TableKey> Clone for ColumnPendingRoute<ColumnKey, RowKey> {
    fn clone(&self) -> Self {
        Self {
            pending: Arc::clone(&self.pending),
            epoch: self.epoch,
            registry: self.registry.clone(),
            table_id: self.table_id,
        }
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> ColumnPendingRoute<ColumnKey, RowKey> {
    pub(crate) const fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn enqueue(&self, change: ColumnChangeSet<ColumnKey>) -> EnqueueOutcome {
        let mut domain = self.pending.columns.lock();
        let outcome = enqueue_columns(&mut domain, self.epoch, change);
        if outcome.accepted() {
            if self.pending.retired.load(Ordering::Acquire) {
                domain.pending = None;
                return EnqueueOutcome::StaleRoute;
            }
            if outcome == EnqueueOutcome::OverflowReset {
                self.pending.note_overflow_reset();
            }
            #[cfg(test)]
            self.pending.run_before_wake_hook();
            wake_layout_and_paint(&self.registry, self.table_id);
        }
        outcome
    }

    pub(crate) fn enqueue_error(&self, error: TableDataError) -> EnqueueOutcome {
        let domain = self.pending.columns.lock();
        self.pending.enqueue_error_for(
            &domain,
            PendingErrorDomain::Columns,
            self.epoch,
            error,
            &self.registry,
            self.table_id,
        )
    }

    pub(crate) fn defer(
        &self,
        routed: RoutedPending<ColumnChangeSet<ColumnKey>>,
    ) -> EnqueueOutcome {
        if routed.epoch != self.epoch {
            return EnqueueOutcome::StaleRoute;
        }
        let mut domain = self.pending.columns.lock();
        let outcome = defer_columns(&mut domain, self.epoch, routed.change);
        if outcome.accepted() {
            if self.pending.retired.load(Ordering::Acquire) {
                domain.pending = None;
                return EnqueueOutcome::StaleRoute;
            }
            if outcome == EnqueueOutcome::OverflowReset {
                self.pending.note_overflow_reset();
            }
            #[cfg(test)]
            self.pending.run_before_wake_hook();
            wake_layout_and_paint(&self.registry, self.table_id);
        }
        outcome
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> PendingRouteLifecycle
    for ColumnPendingRoute<ColumnKey, RowKey>
{
    fn invalidate(&self) {
        let _ = self.pending.invalidate_columns(self.epoch);
    }
}

pub(crate) struct SelectionPendingRoute<ColumnKey: TableKey, RowKey: TableKey> {
    pending: Arc<PendingTableChanges<ColumnKey, RowKey>>,
    epoch: u64,
    registry: Weak<DirtyRegistry>,
    table_id: ElementId,
    known_active: Arc<Mutex<Option<(TableIndex, TableIndex)>>>,
}

impl<ColumnKey: TableKey, RowKey: TableKey> Clone for SelectionPendingRoute<ColumnKey, RowKey> {
    fn clone(&self) -> Self {
        Self {
            pending: Arc::clone(&self.pending),
            epoch: self.epoch,
            registry: self.registry.clone(),
            table_id: self.table_id,
            known_active: Arc::clone(&self.known_active),
        }
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> SelectionPendingRoute<ColumnKey, RowKey> {
    pub(crate) const fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn enqueue(&self, change: SelectionChange<RowKey>) -> EnqueueOutcome {
        let semantic = selection_change_is_semantic(&change.kind);
        let active_changed = *self.known_active.lock() != change.snapshot.cells.active;
        let mut domain = self.pending.selection.lock();
        let outcome = enqueue_selection(&mut domain, self.epoch, change);
        if outcome.accepted() {
            if self.pending.retired.load(Ordering::Acquire) {
                domain.pending = None;
                return EnqueueOutcome::StaleRoute;
            }
            if outcome == EnqueueOutcome::OverflowReset {
                self.pending.note_overflow_reset();
            }
            #[cfg(test)]
            self.pending.run_before_wake_hook();
            wake_selection(&self.registry, self.table_id, semantic, active_changed);
        }
        outcome
    }

    #[cfg(test)]
    pub(crate) fn defer(&self, routed: RoutedPending<SelectionChange<RowKey>>) -> EnqueueOutcome {
        if routed.epoch != self.epoch {
            return EnqueueOutcome::StaleRoute;
        }
        self.enqueue(routed.change)
    }
}

impl<ColumnKey: TableKey, RowKey: TableKey> PendingRouteLifecycle
    for SelectionPendingRoute<ColumnKey, RowKey>
{
    fn invalidate(&self) {
        let _ = self.pending.invalidate_selection(self.epoch);
    }
}

fn wake_layout_and_paint(registry: &Weak<DirtyRegistry>, table_id: ElementId) {
    if let Some(registry) = registry.upgrade() {
        registry.record_layout_changed(table_id);
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
    }
}

fn wake_selection(
    registry: &Weak<DirtyRegistry>,
    table_id: ElementId,
    semantic: bool,
    active_changed: bool,
) {
    if let Some(registry) = registry.upgrade() {
        if active_changed {
            registry.record_layout_changed(table_id);
        }
        registry.mark_dirty_with_kind(table_id, DirtyKind::Paint);
        if semantic {
            registry.record_accessibility_changed(table_id);
        }
    }
}

fn selection_change_is_semantic<RowKey: TableKey>(kind: &SelectionChangeKind<RowKey>) -> bool {
    matches!(
        kind,
        SelectionChangeKind::Rows { .. }
            | SelectionChangeKind::Cells { .. }
            | SelectionChangeKind::ActiveCell { .. }
            | SelectionChangeKind::Reset
    )
}

fn enqueue_data<ColumnKey: TableKey>(
    domain: &mut Domain<DataChangeSet<ColumnKey>>,
    epoch: u64,
    mut incoming: DataChangeSet<ColumnKey>,
) -> EnqueueOutcome {
    if epoch == 0 || domain.active_epoch != epoch {
        return EnqueueOutcome::StaleRoute;
    }
    if incoming.sequence == 0 {
        return EnqueueOutcome::StaleSequence;
    }
    let normalized_overflow = normalize_data(&mut incoming);
    let Some(current) = domain.pending.as_mut() else {
        domain.pending = Some(RoutedPending {
            epoch,
            change: incoming,
        });
        return if normalized_overflow {
            EnqueueOutcome::OverflowReset
        } else {
            EnqueueOutcome::Accepted
        };
    };
    let Ok(gap) = sequence_gap(current.change.sequence, incoming.sequence) else {
        return EnqueueOutcome::StaleSequence;
    };
    let was_reset = matches!(&current.change.kind, DataChangeKind::Reset);
    let overflow = if gap {
        current.change.kind = DataChangeKind::Reset;
        false
    } else {
        merge_data_kind(&mut current.change.kind, incoming.kind)
    };
    current.change.sequence = incoming.sequence;
    current.change.revisions = incoming.revisions;
    if normalized_overflow || overflow {
        current.change.kind = DataChangeKind::Reset;
        if was_reset {
            EnqueueOutcome::Accepted
        } else {
            EnqueueOutcome::OverflowReset
        }
    } else {
        EnqueueOutcome::Accepted
    }
}

fn defer_data<ColumnKey: TableKey>(
    domain: &mut Domain<DataChangeSet<ColumnKey>>,
    epoch: u64,
    mut deferred: DataChangeSet<ColumnKey>,
) -> EnqueueOutcome {
    if epoch == 0 || domain.active_epoch != epoch {
        return EnqueueOutcome::StaleRoute;
    }
    if deferred.sequence == 0 {
        return EnqueueOutcome::StaleSequence;
    }
    let normalized_overflow = normalize_data(&mut deferred);
    let Some(current) = domain.pending.as_mut() else {
        domain.pending = Some(RoutedPending {
            epoch,
            change: deferred,
        });
        return if normalized_overflow {
            EnqueueOutcome::OverflowReset
        } else {
            EnqueueOutcome::Accepted
        };
    };
    let was_reset = matches!(current.change.kind, DataChangeKind::Reset);
    let overflow = if deferred.sequence > current.change.sequence {
        let older = std::mem::replace(&mut current.change, deferred);
        merge_deferred_data_damage(&mut current.change, older)
    } else {
        merge_deferred_data_damage(&mut current.change, deferred)
    };
    if (normalized_overflow || overflow) && !was_reset {
        EnqueueOutcome::OverflowReset
    } else {
        EnqueueOutcome::Accepted
    }
}

fn merge_deferred_data_damage<ColumnKey: TableKey>(
    newer: &mut DataChangeSet<ColumnKey>,
    older: DataChangeSet<ColumnKey>,
) -> bool {
    let was_reset = matches!(newer.kind, DataChangeKind::Reset);
    let gap = newer.sequence != older.sequence
        && older
            .sequence
            .checked_add(1)
            .is_none_or(|next| next != newer.sequence);
    let overflow = if gap {
        newer.kind = DataChangeKind::Reset;
        false
    } else {
        merge_data_kind(&mut newer.kind, older.kind)
    };
    overflow && !was_reset
}

fn normalize_data<ColumnKey: TableKey>(change: &mut DataChangeSet<ColumnKey>) -> bool {
    if data_detail_count(&change.kind) <= MAX_DETAILS {
        return false;
    }
    change.kind = DataChangeKind::Reset;
    true
}

fn data_detail_count<ColumnKey>(kind: &DataChangeKind<ColumnKey>) -> usize {
    match kind {
        DataChangeKind::Cells { rows, columns } => {
            rows.len()
                + match columns {
                    ChangedColumns::All => 1,
                    ChangedColumns::Keys(keys) => keys.len(),
                }
        }
        DataChangeKind::Rows(ranges) => ranges.len(),
        DataChangeKind::Dimensions
        | DataChangeKind::Ordering
        | DataChangeKind::Universe
        | DataChangeKind::Reset => 0,
    }
}

fn merge_data_kind<ColumnKey: TableKey>(
    current: &mut DataChangeKind<ColumnKey>,
    incoming: DataChangeKind<ColumnKey>,
) -> bool {
    let merged = match (current.clone(), incoming) {
        (
            DataChangeKind::Cells { mut rows, columns },
            DataChangeKind::Cells {
                rows: incoming_rows,
                columns: incoming_columns,
            },
        ) => {
            append_unique(&mut rows, incoming_rows);
            let columns = merge_changed_columns(columns, incoming_columns);
            DataChangeKind::Cells { rows, columns }
        }
        (DataChangeKind::Rows(mut rows), DataChangeKind::Rows(incoming_rows)) => {
            append_unique(&mut rows, incoming_rows);
            DataChangeKind::Rows(rows)
        }
        (
            DataChangeKind::Rows(mut rows),
            DataChangeKind::Cells {
                rows: incoming_rows,
                ..
            },
        )
        | (DataChangeKind::Cells { mut rows, .. }, DataChangeKind::Rows(incoming_rows)) => {
            append_unique(&mut rows, incoming_rows);
            DataChangeKind::Rows(rows)
        }
        (left, right) => merge_structural_data(left, right),
    };
    let overflow = data_detail_count(&merged) > MAX_DETAILS;
    *current = if overflow {
        DataChangeKind::Reset
    } else {
        merged
    };
    overflow
}

fn merge_changed_columns<ColumnKey: TableKey>(
    current: ChangedColumns<ColumnKey>,
    incoming: ChangedColumns<ColumnKey>,
) -> ChangedColumns<ColumnKey> {
    match (current, incoming) {
        (ChangedColumns::All, _) | (_, ChangedColumns::All) => ChangedColumns::All,
        (ChangedColumns::Keys(mut keys), ChangedColumns::Keys(incoming)) => {
            append_unique(&mut keys, incoming);
            ChangedColumns::Keys(keys)
        }
    }
}

fn merge_structural_data<ColumnKey>(
    current: DataChangeKind<ColumnKey>,
    incoming: DataChangeKind<ColumnKey>,
) -> DataChangeKind<ColumnKey> {
    if matches!(current, DataChangeKind::Reset) || matches!(incoming, DataChangeKind::Reset) {
        return DataChangeKind::Reset;
    }
    if is_data_value_only(&current) && !is_data_value_only(&incoming) {
        return incoming;
    }
    if !is_data_value_only(&current) && is_data_value_only(&incoming) {
        return current;
    }
    DataChangeKind::Reset
}

fn is_data_value_only<ColumnKey>(kind: &DataChangeKind<ColumnKey>) -> bool {
    matches!(kind, DataChangeKind::Cells { .. } | DataChangeKind::Rows(_))
}

fn enqueue_columns<ColumnKey: TableKey>(
    domain: &mut Domain<ColumnChangeSet<ColumnKey>>,
    epoch: u64,
    mut incoming: ColumnChangeSet<ColumnKey>,
) -> EnqueueOutcome {
    if epoch == 0 || domain.active_epoch != epoch {
        return EnqueueOutcome::StaleRoute;
    }
    if incoming.sequence == 0 {
        return EnqueueOutcome::StaleSequence;
    }
    let normalized_overflow = normalize_columns(&mut incoming);
    let Some(current) = domain.pending.as_mut() else {
        domain.pending = Some(RoutedPending {
            epoch,
            change: incoming,
        });
        return if normalized_overflow {
            EnqueueOutcome::OverflowReset
        } else {
            EnqueueOutcome::Accepted
        };
    };
    let Ok(gap) = sequence_gap(current.change.sequence, incoming.sequence) else {
        return EnqueueOutcome::StaleSequence;
    };
    let previous_metrics_revision = current.change.revisions.metrics;
    let metrics_advanced = incoming.revisions.metrics > previous_metrics_revision;
    let unknown_metric_damage = metrics_advanced && (gap || incoming.metric_damage.is_none());
    let metric_damage = merge_metric_damage(
        current.change.metric_damage.take(),
        incoming.metric_damage.take(),
        unknown_metric_damage,
    );
    let was_reset = matches!(&current.change.kind, ColumnChangeKind::Reset);
    let overflow = if gap {
        current.change.kind = ColumnChangeKind::Reset;
        false
    } else {
        merge_column_kind(&mut current.change.kind, incoming.kind)
    };
    current.change.sequence = incoming.sequence;
    current.change.revisions = incoming.revisions;
    current.change.metric_damage = metric_damage;
    if normalized_overflow || overflow {
        current.change.kind = ColumnChangeKind::Reset;
        if was_reset {
            EnqueueOutcome::Accepted
        } else {
            EnqueueOutcome::OverflowReset
        }
    } else {
        EnqueueOutcome::Accepted
    }
}

fn defer_columns<ColumnKey: TableKey>(
    domain: &mut Domain<ColumnChangeSet<ColumnKey>>,
    epoch: u64,
    mut deferred: ColumnChangeSet<ColumnKey>,
) -> EnqueueOutcome {
    if epoch == 0 || domain.active_epoch != epoch {
        return EnqueueOutcome::StaleRoute;
    }
    if deferred.sequence == 0 {
        return EnqueueOutcome::StaleSequence;
    }
    let normalized_overflow = normalize_columns(&mut deferred);
    let Some(current) = domain.pending.as_mut() else {
        domain.pending = Some(RoutedPending {
            epoch,
            change: deferred,
        });
        return if normalized_overflow {
            EnqueueOutcome::OverflowReset
        } else {
            EnqueueOutcome::Accepted
        };
    };
    let was_reset = matches!(current.change.kind, ColumnChangeKind::Reset);
    let overflow = if deferred.sequence > current.change.sequence {
        let older = std::mem::replace(&mut current.change, deferred);
        merge_deferred_column_damage(&mut current.change, older)
    } else {
        merge_deferred_column_damage(&mut current.change, deferred)
    };
    if (normalized_overflow || overflow) && !was_reset {
        EnqueueOutcome::OverflowReset
    } else {
        EnqueueOutcome::Accepted
    }
}

fn merge_deferred_column_damage<ColumnKey: TableKey>(
    newer: &mut ColumnChangeSet<ColumnKey>,
    mut older: ColumnChangeSet<ColumnKey>,
) -> bool {
    let was_reset = matches!(newer.kind, ColumnChangeKind::Reset);
    let gap = newer.sequence != older.sequence
        && older
            .sequence
            .checked_add(1)
            .is_none_or(|next| next != newer.sequence);
    let metrics_advanced = newer.revisions.metrics > older.revisions.metrics;
    let unknown_metric_damage = metrics_advanced && (gap || newer.metric_damage.is_none());
    newer.metric_damage = merge_metric_damage(
        newer.metric_damage.take(),
        older.metric_damage.take(),
        unknown_metric_damage,
    );
    let overflow = if gap {
        newer.kind = ColumnChangeKind::Reset;
        false
    } else {
        merge_column_kind(&mut newer.kind, older.kind)
    };
    overflow && !was_reset
}

fn normalize_columns<ColumnKey: TableKey>(change: &mut ColumnChangeSet<ColumnKey>) -> bool {
    if change.metric_damage.as_ref().is_some_and(
        |damage| matches!(damage, ColumnMetricDamage::Keys(keys) if keys.len() > MAX_DETAILS),
    ) {
        change.metric_damage = Some(ColumnMetricDamage::All);
    }
    if column_detail_count(&change.kind) <= MAX_DETAILS {
        return false;
    }
    change.kind = ColumnChangeKind::Reset;
    true
}

fn merge_metric_damage<ColumnKey: TableKey>(
    current: Option<ColumnMetricDamage<ColumnKey>>,
    incoming: Option<ColumnMetricDamage<ColumnKey>>,
    unknown: bool,
) -> Option<ColumnMetricDamage<ColumnKey>> {
    if unknown
        || matches!(current.as_ref(), Some(ColumnMetricDamage::All))
        || matches!(incoming.as_ref(), Some(ColumnMetricDamage::All))
    {
        return Some(ColumnMetricDamage::All);
    }
    match (current, incoming) {
        (None, None) => None,
        (Some(damage), None) | (None, Some(damage)) => Some(damage),
        (Some(ColumnMetricDamage::Keys(mut keys)), Some(ColumnMetricDamage::Keys(incoming))) => {
            append_unique(&mut keys, incoming);
            if keys.len() > MAX_DETAILS {
                Some(ColumnMetricDamage::All)
            } else {
                Some(ColumnMetricDamage::Keys(keys))
            }
        }
        (Some(ColumnMetricDamage::All), _) | (_, Some(ColumnMetricDamage::All)) => {
            Some(ColumnMetricDamage::All)
        }
    }
}

fn column_detail_count(kind: &ColumnChangeKind) -> usize {
    match kind {
        ColumnChangeKind::Descriptors(ranges) | ColumnChangeKind::Metrics(ranges) => ranges.len(),
        ColumnChangeKind::Dimensions
        | ColumnChangeKind::Order
        | ColumnChangeKind::Schema
        | ColumnChangeKind::Reset => 0,
    }
}

fn merge_column_kind(current: &mut ColumnChangeKind, incoming: ColumnChangeKind) -> bool {
    let merged = match (current.clone(), incoming) {
        (ColumnChangeKind::Descriptors(mut ranges), ColumnChangeKind::Descriptors(incoming)) => {
            append_unique(&mut ranges, incoming);
            ColumnChangeKind::Descriptors(ranges)
        }
        (ColumnChangeKind::Metrics(mut ranges), ColumnChangeKind::Metrics(incoming)) => {
            append_unique(&mut ranges, incoming);
            ColumnChangeKind::Metrics(ranges)
        }
        (left, right) => merge_structural_columns(left, right),
    };
    let overflow = column_detail_count(&merged) > MAX_DETAILS;
    *current = if overflow {
        ColumnChangeKind::Reset
    } else {
        merged
    };
    overflow
}

fn merge_structural_columns(
    current: ColumnChangeKind,
    incoming: ColumnChangeKind,
) -> ColumnChangeKind {
    if matches!(current, ColumnChangeKind::Reset) || matches!(incoming, ColumnChangeKind::Reset) {
        return ColumnChangeKind::Reset;
    }
    if is_column_value_only(&current) && !is_column_value_only(&incoming) {
        return incoming;
    }
    if !is_column_value_only(&current) && is_column_value_only(&incoming) {
        return current;
    }
    ColumnChangeKind::Reset
}

fn is_column_value_only(kind: &ColumnChangeKind) -> bool {
    matches!(
        kind,
        ColumnChangeKind::Descriptors(_) | ColumnChangeKind::Metrics(_)
    )
}

fn enqueue_selection<RowKey: TableKey>(
    domain: &mut Domain<SelectionChange<RowKey>>,
    epoch: u64,
    mut incoming: SelectionChange<RowKey>,
) -> EnqueueOutcome {
    if epoch == 0 || domain.active_epoch != epoch {
        return EnqueueOutcome::StaleRoute;
    }
    if incoming.sequence == 0 {
        return EnqueueOutcome::StaleSequence;
    }
    let normalized_overflow = normalize_selection(&mut incoming);
    let Some(current) = domain.pending.as_mut() else {
        domain.pending = Some(RoutedPending {
            epoch,
            change: incoming,
        });
        return if normalized_overflow {
            EnqueueOutcome::OverflowReset
        } else {
            EnqueueOutcome::Accepted
        };
    };
    let Ok(gap) = sequence_gap(current.change.sequence, incoming.sequence) else {
        return EnqueueOutcome::StaleSequence;
    };
    let was_reset = matches!(&current.change.kind, SelectionChangeKind::Reset);
    let overflow = if gap {
        current.change.kind = SelectionChangeKind::Reset;
        false
    } else {
        merge_selection_kind(&mut current.change.kind, incoming.kind)
    };
    current.change.sequence = incoming.sequence;
    current.change.snapshot = incoming.snapshot;
    if normalized_overflow || overflow {
        current.change.kind = SelectionChangeKind::Reset;
        if was_reset {
            EnqueueOutcome::Accepted
        } else {
            EnqueueOutcome::OverflowReset
        }
    } else {
        EnqueueOutcome::Accepted
    }
}

fn normalize_selection<RowKey: TableKey>(change: &mut SelectionChange<RowKey>) -> bool {
    if selection_detail_count(&change.kind) <= MAX_DETAILS {
        return false;
    }
    change.kind = SelectionChangeKind::Reset;
    true
}

fn selection_detail_count<RowKey: TableKey>(kind: &SelectionChangeKind<RowKey>) -> usize {
    match kind {
        SelectionChangeKind::Rows {
            changed_keys,
            changed_ranges,
            ..
        } => changed_keys.len() + changed_ranges.len(),
        SelectionChangeKind::Cells { changed_regions } => changed_regions.len(),
        SelectionChangeKind::ActiveCell { .. } | SelectionChangeKind::Reset => 0,
    }
}

fn merge_selection_kind<RowKey: TableKey>(
    current: &mut SelectionChangeKind<RowKey>,
    incoming: SelectionChangeKind<RowKey>,
) -> bool {
    let merged = match (current.clone(), incoming) {
        (
            SelectionChangeKind::Rows {
                changed_keys,
                changed_ranges,
                all_except_changed,
            },
            SelectionChangeKind::Rows {
                changed_keys: incoming_keys,
                changed_ranges: incoming_ranges,
                all_except_changed: incoming_all_except,
            },
        ) => {
            let mut keys = SmallVec::<[RowKey; 8]>::from_vec(changed_keys.to_vec());
            append_unique(&mut keys, incoming_keys.iter().cloned());
            let mut ranges =
                SmallVec::<[kui::composites::AxisRange; 8]>::from_vec(changed_ranges.to_vec());
            append_unique(&mut ranges, incoming_ranges.iter().copied());
            SelectionChangeKind::Rows {
                changed_keys: Arc::from(keys.into_vec()),
                changed_ranges: Arc::from(ranges.into_vec()),
                all_except_changed: all_except_changed || incoming_all_except,
            }
        }
        (
            SelectionChangeKind::Cells { changed_regions },
            SelectionChangeKind::Cells {
                changed_regions: incoming,
            },
        ) => {
            let mut regions = changed_regions;
            append_unique(&mut regions, incoming.iter().copied());
            SelectionChangeKind::Cells {
                changed_regions: regions,
            }
        }
        (
            SelectionChangeKind::ActiveCell { old, .. },
            SelectionChangeKind::ActiveCell { new, .. },
        ) => SelectionChangeKind::ActiveCell { old, new },
        _ => SelectionChangeKind::Reset,
    };
    let overflow = selection_detail_count(&merged) > MAX_DETAILS;
    *current = if overflow {
        SelectionChangeKind::Reset
    } else {
        merged
    };
    overflow
}

fn append_unique<T, const N: usize>(
    current: &mut SmallVec<[T; N]>,
    incoming: impl IntoIterator<Item = T>,
) where
    T: Eq,
    [T; N]: smallvec::Array<Item = T>,
{
    for value in incoming {
        if !current.contains(&value) {
            current.push(value);
        }
    }
}

fn sequence_gap(current: u64, incoming: u64) -> Result<bool, ()> {
    if incoming == 0 || incoming <= current {
        return Err(());
    }
    let next = current.checked_add(1).ok_or(())?;
    Ok(incoming != next)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, mpsc};
    use std::thread;
    use std::time::Duration;

    use kui::composites::{AxisRange, CellRange, TableIndex};
    use smallvec::smallvec;

    use super::*;
    use crate::selection::TableSelection;
    use crate::source::{ColumnRevisions, DataRevisions, TableErrorKind};

    fn data(sequence: u64, row: u64) -> DataChangeSet<u64> {
        DataChangeSet {
            sequence,
            revisions: DataRevisions {
                content: sequence,
                ..DataRevisions::default()
            },
            kind: DataChangeKind::Rows(smallvec![AxisRange::from_u64(row, row + 1).unwrap()]),
        }
    }

    fn columns(sequence: u64, column: u64) -> ColumnChangeSet<u64> {
        ColumnChangeSet {
            sequence,
            revisions: ColumnRevisions {
                content: sequence,
                ..ColumnRevisions::default()
            },
            kind: ColumnChangeKind::Descriptors(smallvec![
                AxisRange::from_u64(column, column + 1).unwrap()
            ]),
            metric_damage: None,
        }
    }

    fn selection(sequence: u64) -> SelectionChange<u64> {
        SelectionChange {
            sequence,
            snapshot: Arc::new(TableSelection::default()),
            kind: SelectionChangeKind::Cells {
                changed_regions: smallvec![CellRange::new(
                    AxisRange::from_u64(sequence, sequence + 1).unwrap(),
                    AxisRange::from_u64(0, 1).unwrap(),
                )],
            },
        }
    }

    fn invalid_error(message: &'static str) -> TableDataError {
        TableDataError::invalid(message)
    }

    fn setup() -> (
        Arc<PendingTableChanges<u64, u64>>,
        Arc<DirtyRegistry>,
        ElementId,
    ) {
        (
            Arc::new(PendingTableChanges::new()),
            Arc::new(DirtyRegistry::new()),
            ElementId::new(),
        )
    }

    #[test]
    fn domains_attribute_only_their_owned_dirty_lanes() {
        let (pending, registry, id) = setup();
        let data_route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(data_route.enqueue(data(1, 0)), EnqueueOutcome::Accepted);
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
        assert!(!registry.is_dirty(id));
        assert!(!registry.is_accessibility_changed(id));

        registry.clear();
        let selection_route = pending
            .activate_selection(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(
            selection_route.enqueue(selection(1)),
            EnqueueOutcome::Accepted
        );
        assert!(!registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
        assert!(registry.is_accessibility_changed(id));
        assert!(!registry.is_dirty(id));
    }

    #[test]
    fn route_invalidation_rejects_captured_callback_without_a_wake() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert!(pending.invalidate_data(route.epoch()));
        assert_eq!(route.enqueue(data(1, 0)), EnqueueOutcome::StaleRoute);
        assert!(!registry.is_layout_changed(id));
        assert!(!registry.is_paint_only(id));
    }

    #[test]
    fn presentation_error_slot_is_bounded_latest_and_domain_attributed() {
        let (pending, registry, id) = setup();
        let data_route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let column_route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();

        assert_eq!(
            data_route.enqueue_error(invalid_error("data mismatch")),
            EnqueueOutcome::Accepted
        );
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
        assert!(!registry.is_accessibility_changed(id));

        registry.clear();
        assert_eq!(
            column_route.enqueue_error(invalid_error("column mismatch")),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            pending.drain_error(),
            Some(invalid_error("column mismatch")),
            "the bounded slot must retain only the latest presentation error"
        );
        assert!(pending.drain_error().is_none());

        assert_eq!(
            data_route.enqueue_error(invalid_error("stale data mismatch")),
            EnqueueOutcome::Accepted
        );
        assert!(pending.invalidate_data(data_route.epoch()));
        assert!(
            pending.drain_error().is_none(),
            "replacing a source must clear that route's queued error"
        );

        assert_eq!(
            column_route.enqueue_error(invalid_error("live column mismatch")),
            EnqueueOutcome::Accepted
        );
        assert!(
            !pending.invalidate_data(data_route.epoch()),
            "the data route was already invalidated"
        );
        assert_eq!(
            pending.drain_error(),
            Some(invalid_error("live column mismatch")),
            "invalidating another domain may not clear the live domain's error"
        );
    }

    #[test]
    fn error_enqueue_rechecks_epoch_after_acquiring_domain_lock() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let guard = pending.data.lock();
        let worker =
            thread::spawn(move || route.enqueue_error(invalid_error("racing replacement")));
        let mut guard = guard;
        guard.active_epoch = 0;
        guard.pending = None;
        drop(guard);

        assert_eq!(worker.join().unwrap(), EnqueueOutcome::StaleRoute);
        assert!(pending.drain_error().is_none());
        assert!(!registry.is_layout_changed(id));
        assert!(!registry.is_paint_only(id));
    }

    #[test]
    fn enqueue_rechecks_epoch_after_acquiring_domain_lock() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let guard = pending.data.lock();
        let worker = thread::spawn(move || route.enqueue(data(1, 0)));
        let mut guard = guard;
        guard.active_epoch = 0;
        guard.pending = None;
        drop(guard);
        assert_eq!(worker.join().unwrap(), EnqueueOutcome::StaleRoute);
        assert!(!registry.is_layout_changed(id));
        assert!(!registry.is_paint_only(id));
    }

    #[test]
    fn domains_have_independent_epochs_and_invalidation() {
        let (pending, registry, id) = setup();
        let data_route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let column_route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(data_route.epoch(), 1);
        assert_eq!(column_route.epoch(), 1);
        assert!(pending.invalidate_data(data_route.epoch()));
        registry.clear();
        assert_eq!(
            column_route.enqueue(columns(1, 0)),
            EnqueueOutcome::Accepted
        );
        assert!(registry.is_layout_changed(id));
        assert_eq!(pending.active_data_epoch(), 0);
        assert_eq!(pending.active_column_epoch(), 1);
    }

    #[test]
    fn all_route_retirement_rejects_every_captured_callback_until_remount() {
        let (pending, registry, id) = setup();
        let data_route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let column_route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        let selection_route = pending
            .activate_selection(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(data_route.enqueue(data(1, 0)), EnqueueOutcome::Accepted);
        assert_eq!(
            column_route.enqueue(columns(1, 0)),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            selection_route.enqueue(selection(1)),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            data_route.enqueue_error(invalid_error("retired error")),
            EnqueueOutcome::Accepted
        );

        registry.clear();
        pending.retire_all(
            data_route.epoch(),
            column_route.epoch(),
            selection_route.epoch(),
        );
        assert_eq!(pending.active_data_epoch(), 0);
        assert_eq!(pending.active_column_epoch(), 0);
        assert_eq!(pending.active_selection_epoch(), 0);
        assert!(pending.drain_data().is_none());
        assert!(pending.drain_columns().is_none());
        assert!(pending.drain_selection().is_none());
        assert!(pending.drain_error().is_none());
        assert_eq!(data_route.enqueue(data(2, 1)), EnqueueOutcome::StaleRoute);
        assert_eq!(
            column_route.enqueue(columns(2, 1)),
            EnqueueOutcome::StaleRoute
        );
        assert_eq!(
            selection_route.enqueue(selection(2)),
            EnqueueOutcome::StaleRoute
        );
        assert!(!registry.is_layout_changed(id));
        assert!(!registry.is_paint_only(id));
        assert!(!registry.is_accessibility_changed(id));

        let retired_error = match pending.activate_data(Arc::downgrade(&registry), id) {
            Ok(_) => panic!("retired callback routes must reject activation"),
            Err(error) => error,
        };
        assert_eq!(retired_error.kind, TableErrorKind::InvalidSource);
        pending.begin_mount().unwrap();
        assert_eq!(
            pending
                .activate_data(Arc::downgrade(&registry), id)
                .unwrap()
                .epoch(),
            2
        );
        assert_eq!(
            pending
                .activate_columns(Arc::downgrade(&registry), id)
                .unwrap()
                .epoch(),
            2
        );
        assert_eq!(
            pending
                .activate_selection(Arc::downgrade(&registry), id)
                .unwrap()
                .epoch(),
            2
        );
    }

    #[test]
    fn ninth_disjoint_detail_coalesces_to_one_reset() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        for sequence in 1..=8 {
            assert_eq!(
                route.enqueue(data(sequence, sequence)),
                EnqueueOutcome::Accepted
            );
        }
        assert_eq!(route.enqueue(data(9, 9)), EnqueueOutcome::OverflowReset);
        assert_eq!(pending.overflow_resets(), 1);
        assert_eq!(route.enqueue(data(10, 10)), EnqueueOutcome::Accepted);
        assert_eq!(pending.overflow_resets(), 1);
        assert!(matches!(
            pending.drain_data().unwrap().change.kind,
            DataChangeKind::Reset
        ));
        assert!(pending.drain_data().is_none());
    }

    #[test]
    fn oversized_single_publication_is_normalized_before_storage() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        let ranges = (0..9)
            .map(|column| AxisRange::from_u64(column, column + 1).unwrap())
            .collect();
        let change = ColumnChangeSet {
            sequence: 1,
            revisions: ColumnRevisions::default(),
            kind: ColumnChangeKind::Descriptors(ranges),
            metric_damage: None,
        };
        assert_eq!(route.enqueue(change), EnqueueOutcome::OverflowReset);
        assert!(matches!(
            pending.drain_columns().unwrap().change.kind,
            ColumnChangeKind::Reset
        ));
    }

    #[test]
    fn order_and_metrics_coalescing_preserves_stable_key_metric_damage() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(
            route.enqueue(ColumnChangeSet {
                sequence: 1,
                revisions: ColumnRevisions {
                    order: 1,
                    ..ColumnRevisions::default()
                },
                kind: ColumnChangeKind::Order,
                metric_damage: None,
            }),
            EnqueueOutcome::Accepted,
        );
        assert_eq!(
            route.enqueue(ColumnChangeSet {
                sequence: 2,
                revisions: ColumnRevisions {
                    order: 1,
                    metrics: 1,
                    ..ColumnRevisions::default()
                },
                kind: ColumnChangeKind::Metrics(smallvec![AxisRange::from_u64(0, 1).unwrap()]),
                metric_damage: Some(ColumnMetricDamage::Keys(smallvec![77])),
            }),
            EnqueueOutcome::Accepted,
        );

        let change = pending.drain_columns().unwrap().into_change();
        assert!(matches!(change.kind, ColumnChangeKind::Order));
        let damage = change.metric_damage.expect("metric evidence survives");
        assert!(damage.affects(&77));
        assert!(!damage.affects(&0));
    }

    #[test]
    fn sequence_gap_resets_without_claiming_detail_overflow() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(route.enqueue(data(1, 0)), EnqueueOutcome::Accepted);
        assert_eq!(route.enqueue(data(3, 1)), EnqueueOutcome::Accepted);
        assert!(matches!(
            pending.drain_data().unwrap().change.kind,
            DataChangeKind::Reset
        ));
    }

    #[test]
    fn deferred_change_reinserts_and_wakes_the_same_route() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        route.enqueue(data(1, 0));
        let drained = pending.drain_data().unwrap();
        registry.clear();
        assert_eq!(route.defer(drained), EnqueueOutcome::Accepted);
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
        assert_eq!(pending.drain_data().unwrap().change.sequence, 1);
    }

    #[test]
    fn deferred_data_merges_older_damage_into_a_newer_pending_change() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(route.enqueue(data(1, 10)), EnqueueOutcome::Accepted);
        let drained = pending.drain_data().unwrap();
        assert_eq!(route.enqueue(data(2, 20)), EnqueueOutcome::Accepted);
        registry.clear();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wake_count = Arc::clone(&wakes);
        *pending.before_wake.lock() = Some(Arc::new(move || {
            wake_count.fetch_add(1, Ordering::Relaxed);
        }));

        assert_eq!(route.defer(drained), EnqueueOutcome::Accepted);

        let merged = pending.drain_data().unwrap().into_change();
        assert_eq!(merged.sequence, 2);
        assert_eq!(merged.revisions.content, 2);
        let DataChangeKind::Rows(rows) = merged.kind else {
            panic!("deferred data damage must remain bounded row detail");
        };
        assert_eq!(
            rows.as_slice(),
            &[
                AxisRange::from_u64(20, 21).unwrap(),
                AxisRange::from_u64(10, 11).unwrap(),
            ],
        );
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
    }

    #[test]
    fn deferred_columns_merge_older_metric_damage_into_a_newer_pending_change() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        let metric_change = |sequence, column, key| ColumnChangeSet {
            sequence,
            revisions: ColumnRevisions {
                content: sequence,
                metrics: sequence,
                ..ColumnRevisions::default()
            },
            kind: ColumnChangeKind::Metrics(smallvec![
                AxisRange::from_u64(column, column + 1).unwrap()
            ]),
            metric_damage: Some(ColumnMetricDamage::Keys(smallvec![key])),
        };
        assert_eq!(
            route.enqueue(metric_change(1, 10, 110)),
            EnqueueOutcome::Accepted,
        );
        let drained = pending.drain_columns().unwrap();
        assert_eq!(
            route.enqueue(metric_change(2, 20, 220)),
            EnqueueOutcome::Accepted,
        );
        registry.clear();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wake_count = Arc::clone(&wakes);
        *pending.before_wake.lock() = Some(Arc::new(move || {
            wake_count.fetch_add(1, Ordering::Relaxed);
        }));

        assert_eq!(route.defer(drained), EnqueueOutcome::Accepted);

        let merged = pending.drain_columns().unwrap().into_change();
        assert_eq!(merged.sequence, 2);
        assert_eq!(merged.revisions.metrics, 2);
        let ColumnChangeKind::Metrics(ranges) = merged.kind else {
            panic!("deferred column damage must remain bounded metric detail");
        };
        assert_eq!(
            ranges.as_slice(),
            &[
                AxisRange::from_u64(20, 21).unwrap(),
                AxisRange::from_u64(10, 11).unwrap(),
            ],
        );
        let Some(ColumnMetricDamage::Keys(keys)) = merged.metric_damage else {
            panic!("deferred stable-key metric evidence must survive");
        };
        assert_eq!(keys.as_slice(), &[220, 110]);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
    }

    #[test]
    fn oversized_deferred_data_promotes_a_newer_slot_to_reset_exactly_once() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(route.enqueue(data(3, 30)), EnqueueOutcome::Accepted);
        let oversized = |sequence| DataChangeSet {
            sequence,
            revisions: DataRevisions {
                content: sequence,
                ..DataRevisions::default()
            },
            kind: DataChangeKind::Rows(
                (0..=MAX_DETAILS)
                    .map(|row| AxisRange::from_u64(row as u64, row as u64 + 1).unwrap())
                    .collect(),
            ),
        };

        assert_eq!(
            route.defer(RoutedPending {
                epoch: route.epoch(),
                change: oversized(2),
            }),
            EnqueueOutcome::OverflowReset,
        );
        assert_eq!(pending.overflow_resets(), 1);
        assert_eq!(
            route.defer(RoutedPending {
                epoch: route.epoch(),
                change: oversized(1),
            }),
            EnqueueOutcome::Accepted,
        );
        assert_eq!(pending.overflow_resets(), 1);
        let merged = pending.drain_data().unwrap().into_change();
        assert_eq!(merged.sequence, 3);
        assert_eq!(merged.revisions.content, 3);
        assert!(matches!(merged.kind, DataChangeKind::Reset));
    }

    #[test]
    fn oversized_deferred_columns_promote_a_newer_slot_to_reset_exactly_once() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(route.enqueue(columns(3, 30)), EnqueueOutcome::Accepted);
        let oversized = |sequence| ColumnChangeSet {
            sequence,
            revisions: ColumnRevisions {
                content: sequence,
                ..ColumnRevisions::default()
            },
            kind: ColumnChangeKind::Descriptors(
                (0..=MAX_DETAILS)
                    .map(|column| AxisRange::from_u64(column as u64, column as u64 + 1).unwrap())
                    .collect(),
            ),
            metric_damage: None,
        };

        assert_eq!(
            route.defer(RoutedPending {
                epoch: route.epoch(),
                change: oversized(2),
            }),
            EnqueueOutcome::OverflowReset,
        );
        assert_eq!(pending.overflow_resets(), 1);
        assert_eq!(
            route.defer(RoutedPending {
                epoch: route.epoch(),
                change: oversized(1),
            }),
            EnqueueOutcome::Accepted,
        );
        assert_eq!(pending.overflow_resets(), 1);
        let merged = pending.drain_columns().unwrap().into_change();
        assert_eq!(merged.sequence, 3);
        assert_eq!(merged.revisions.content, 3);
        assert!(matches!(merged.kind, ColumnChangeKind::Reset));
    }

    #[test]
    fn stale_defer_cannot_cross_source_replacement() {
        let (pending, registry, id) = setup();
        let old = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        old.enqueue(data(1, 0));
        let drained = pending.drain_data().unwrap();
        pending.invalidate_data(old.epoch());
        let replacement = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        registry.clear();
        assert_eq!(old.defer(drained), EnqueueOutcome::StaleRoute);
        assert!(pending.drain_data().is_none());
        assert_eq!(pending.active_data_epoch(), replacement.epoch());
        assert!(!registry.is_layout_changed(id));
    }

    #[test]
    fn epoch_exhaustion_permanently_retires_only_the_exhausted_domain() {
        let (pending, registry, id) = setup();
        let data_route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let column_route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        let selection_route = pending
            .activate_selection(Arc::downgrade(&registry), id)
            .unwrap();
        data_route.enqueue(data(1, 0));
        pending.data.lock().next_epoch = u64::MAX;

        let first_error = match pending.activate_data(Arc::downgrade(&registry), id) {
            Ok(_) => panic!("the data route must reject epoch exhaustion"),
            Err(error) => error,
        };
        let repeated_error = match pending.activate_data(Arc::downgrade(&registry), id) {
            Ok(_) => panic!("an exhausted data route must remain permanently inactive"),
            Err(error) => error,
        };
        assert_eq!(first_error.kind, TableErrorKind::InvalidSource);
        assert_eq!(repeated_error.kind, TableErrorKind::InvalidSource);
        assert!(
            first_error
                .message
                .contains("data callback route epoch exhausted")
        );
        assert_eq!(first_error, repeated_error);
        assert_eq!(pending.active_data_epoch(), 0);
        assert!(pending.drain_data().is_none());
        assert_eq!(data_route.enqueue(data(2, 1)), EnqueueOutcome::StaleRoute);

        registry.clear();
        assert_eq!(
            column_route.enqueue(columns(1, 0)),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            selection_route.enqueue(selection(1)),
            EnqueueOutcome::Accepted
        );
        assert_eq!(pending.active_column_epoch(), column_route.epoch());
        assert_eq!(pending.active_selection_epoch(), selection_route.epoch());
        assert!(pending.drain_columns().is_some());
        assert!(pending.drain_selection().is_some());
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
        assert!(registry.is_accessibility_changed(id));
    }

    #[test]
    fn clear_and_drain_are_domain_scoped() {
        let (pending, registry, id) = setup();
        let data_route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let selection_route = pending
            .activate_selection(Arc::downgrade(&registry), id)
            .unwrap();
        data_route.enqueue(data(1, 0));
        selection_route.enqueue(selection(1));
        assert!(pending.clear_data(data_route.epoch()));
        assert!(pending.drain_data().is_none());
        assert!(pending.drain_selection().is_some());
        assert_eq!(pending.active_selection_epoch(), selection_route.epoch());

        let column_route = pending
            .activate_columns(Arc::downgrade(&registry), id)
            .unwrap();
        column_route.enqueue(columns(1, 0));
        let deferred_column = pending.drain_columns().unwrap();
        assert_eq!(
            column_route.defer(deferred_column),
            EnqueueOutcome::Accepted
        );
        assert!(pending.clear_columns(column_route.epoch()));
        assert!(pending.invalidate_columns(column_route.epoch()));

        selection_route.enqueue(selection(2));
        let deferred_selection = pending.drain_selection().unwrap();
        assert_eq!(
            selection_route.defer(deferred_selection),
            EnqueueOutcome::Accepted
        );
        assert!(pending.clear_selection(selection_route.epoch()));
        assert!(pending.invalidate_selection(selection_route.epoch()));
    }

    #[test]
    fn routed_pending_accessors_preserve_exact_epoch_and_change() {
        let routed = RoutedPending {
            epoch: 7,
            change: data(1, TableIndex::ZERO.get()),
        };
        assert_eq!(routed.epoch(), 7);
        assert_eq!(routed.change().sequence, 1);
        assert_eq!(routed.into_change().sequence, 1);
    }

    #[test]
    fn zero_and_exhausted_sequences_are_never_stored_as_candidates() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert_eq!(route.enqueue(data(0, 0)), EnqueueOutcome::StaleSequence);
        assert!(pending.drain_data().is_none());

        let maximum = DataChangeSet {
            sequence: u64::MAX,
            revisions: DataRevisions::default(),
            kind: DataChangeKind::Reset,
        };
        assert_eq!(route.enqueue(maximum), EnqueueOutcome::Accepted);
        let impossible_successor = DataChangeSet {
            sequence: u64::MAX,
            revisions: DataRevisions::default(),
            kind: DataChangeKind::Reset,
        };
        assert_eq!(
            route.enqueue(impossible_successor),
            EnqueueOutcome::StaleSequence
        );
    }

    #[test]
    fn invalidation_waits_for_an_accepted_callbacks_attributed_wake() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let epoch = route.epoch();
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let entered_hook = Arc::clone(&entered);
        let release_hook = Arc::clone(&release);
        *pending.before_wake.lock() = Some(Arc::new(move || {
            entered_hook.wait();
            release_hook.wait();
        }));

        let callback = thread::spawn(move || route.enqueue(data(1, 0)));
        entered.wait();
        let pending_for_invalidation = Arc::clone(&pending);
        let (finished_tx, finished_rx) = mpsc::channel();
        let invalidation = thread::spawn(move || {
            let invalidated = pending_for_invalidation.invalidate_data(epoch);
            finished_tx.send(invalidated).unwrap();
        });
        assert!(finished_rx.recv_timeout(Duration::from_millis(25)).is_err());
        release.wait();
        assert_eq!(callback.join().unwrap(), EnqueueOutcome::Accepted);
        assert!(finished_rx.recv_timeout(Duration::from_secs(1)).unwrap());
        invalidation.join().unwrap();
        assert!(registry.is_layout_changed(id));
        assert!(registry.is_paint_only(id));
    }

    #[test]
    fn uncommitted_route_activation_rolls_back_its_exact_epoch() {
        let (pending, registry, id) = setup();
        let route = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        let epoch = route.epoch();

        drop(PendingRouteActivation::new(route));

        assert_eq!(pending.active_data_epoch(), 0);
        let replacement = pending
            .activate_data(Arc::downgrade(&registry), id)
            .unwrap();
        assert!(replacement.epoch() > epoch);
    }

    #[test]
    fn committed_route_activation_transfers_live_route_ownership() {
        let (pending, registry, id) = setup();
        let activation = PendingRouteActivation::new(
            pending
                .activate_selection(Arc::downgrade(&registry), id)
                .unwrap(),
        );

        let route = activation.commit();

        assert_eq!(pending.active_selection_epoch(), route.epoch());
        assert!(pending.invalidate_selection(route.epoch()));
    }
}
